//! What the engine lets into a store, an excerpt or an error (spec section 7.2).

use std::sync::{Arc, Mutex, PoisonError};

use serde_json::{Map, Value};
use zeroize::Zeroizing;

use crate::lang::MAX_VALUE_DEPTH;
use crate::limits;
use crate::ports::{BoxFuture, SecretError, SecretRef, SecretStore, SecretValue};
use crate::secrets::{credential_name, strict_secret_shape};

const MAX_REGISTERED: usize = 16;
const REDACTED: &str = "<redacted>";
const SECRET: &str = "<secret>";

/// The secrets one run fetched. A fetched value is registered here (it is wiped when the
/// scrubber is dropped) and its exact occurrences in anything stored become `<secret>`.
#[derive(Default)]
pub(crate) struct Scrubber {
    values: Mutex<Vec<Zeroizing<Vec<u8>>>>,
}

impl Scrubber {
    fn register(&self, bytes: &[u8]) {
        if !(limits::MIN_SECRET_BYTES..=limits::MAX_SECRET_BYTES).contains(&bytes.len()) {
            return;
        }
        let mut v = self.values.lock().unwrap_or_else(PoisonError::into_inner);
        if v.len() < MAX_REGISTERED && !v.iter().any(|x| x.as_slice() == bytes) {
            v.push(Zeroizing::new(bytes.to_vec()));
        }
    }

    fn scrub_text(&self, s: &str) -> Option<String> {
        let v = self.values.lock().unwrap_or_else(PoisonError::into_inner);
        let mut out: Option<String> = None;
        for secret in v.iter() {
            let Ok(needle) = std::str::from_utf8(secret) else {
                continue;
            };
            let hay = out.as_deref().unwrap_or(s);
            if hay.contains(needle) {
                out = Some(hay.replace(needle, SECRET));
            }
        }
        out
    }

    /// A copy of `v` that is safe to store, and whether anything had to change: values
    /// under credential-looking key names, strings shaped like a credential and exact
    /// occurrences of a fetched secret are replaced.
    pub(crate) fn scrub(&self, v: &Value) -> (Value, bool) {
        let mut changed = false;
        let out = self.walk(v, 0, &mut changed);
        (out, changed)
    }

    fn walk(&self, v: &Value, depth: usize, changed: &mut bool) -> Value {
        if depth > MAX_VALUE_DEPTH {
            *changed = true;
            return Value::String(REDACTED.to_owned());
        }
        match v {
            Value::String(s) => {
                if let Some(t) = self.scrub_text(s) {
                    *changed = true;
                    Value::String(t)
                } else if strict_secret_shape(s) {
                    *changed = true;
                    Value::String(REDACTED.to_owned())
                } else {
                    v.clone()
                }
            }
            Value::Array(a) => {
                Value::Array(a.iter().map(|x| self.walk(x, depth + 1, changed)).collect())
            }
            Value::Object(m) => {
                let mut o = Map::new();
                for (k, x) in m {
                    if credential_name(k) {
                        *changed = true;
                        o.insert(k.clone(), Value::String(REDACTED.to_owned()));
                    } else {
                        o.insert(k.clone(), self.walk(x, depth + 1, changed));
                    }
                }
                Value::Object(o)
            }
            other => other.clone(),
        }
    }
}

/// The secret store an executor sees: the host's store, and every value it hands out is
/// registered with the run's scrubber.
pub(crate) struct ScrubbingSecrets {
    pub(crate) inner: Arc<dyn SecretStore>,
    pub(crate) scrub: Arc<Scrubber>,
}

impl SecretStore for ScrubbingSecrets {
    fn get<'a>(&'a self, r: &'a SecretRef) -> BoxFuture<'a, Result<SecretValue, SecretError>> {
        Box::pin(async move {
            let v = self.inner.get(r).await?;
            self.scrub.register(v.expose());
            Ok(v)
        })
    }
}
