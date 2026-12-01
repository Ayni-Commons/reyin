//! Keyed effects for the flow and connection methods (every mutating method dedupes on the forwarded key).
//!
//! The dispatcher releases an idempotency key left `in_progress` by a crash when the daemon
//! starts, which is safe only if every mutating effect dedupes on that forwarded key itself.
//! [`run_once`] writes the intent of `(method, key)` to the fsynced [`Ledger`] before the
//! effect runs: a retry after a crash finds the intent and never runs the effect a second
//! time (the outcome is then reported unknown unless it was recorded). Without a key the
//! effect runs as it is; the methods that accept a missing key are the ones that repeat
//! harmlessly (pause, quarantine, set_enabled to the same value).
//!
//! The ledger entry also keeps the fingerprint of the call's parameters (the dispatcher's own
//! key row is freed at start, so after a crash only the ledger remembers the call): the same
//! key with other parameters is a conflict (`-32011`), never the first call's replay.
//!
//! The ledger and the audit rows hold identifiers only.

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::Value;

use crate::api::{ApiError, HandlerError, IdemKey, Reply};
use crate::batch_service::{Claim, Ledger};

/// What an effect that failed tells [`run_once`].
#[derive(Debug)]
pub enum Failure {
    /// Nothing changed: the intent is forgotten and the key may be used again.
    NoEffect(ApiError),
    /// The effect may have happened: the key stays blocked.
    Unknown,
}

impl From<ApiError> for Failure {
    fn from(e: ApiError) -> Self {
        Self::NoEffect(e)
    }
}

/// The audit target of a result: the first of these members that is a string.
fn target_of(v: &Value) -> String {
    // A flow import that renamed connections records the mapping: `flow:alias:host:...`
    // (slugs hold no `:`). Over the 128-character target limit it falls back to the flow id.
    if let (Some(id), Some(r)) = (
        v.get("flow_id").and_then(Value::as_str),
        v.get("renamed_connections").and_then(Value::as_array),
    ) {
        let mut t = id.to_owned();
        for p in r {
            if let (Some(a), Some(h)) = (
                p.get("alias").and_then(Value::as_str),
                p.get("host").and_then(Value::as_str),
            ) {
                t = format!("{t}:{a}:{h}");
            }
        }
        if t.len() <= 128 {
            return t;
        }
    }
    for k in ["run_id", "flow_id", "connection", "batch_id"] {
        if let Some(s) = v.get(k).and_then(Value::as_str) {
            return s.to_owned();
        }
    }
    String::new()
}

/// Runs `effect` once per idempotency key.
///
/// `effects` counts the effects that really ran (tests read it: a replay or a blocked key
/// leaves it unchanged).
///
/// # Errors
/// [`HandlerError::Ambiguous`] when the key's outcome is unknown, or the failure of the
/// effect.
pub async fn run_once<F>(
    ledger: &Arc<Ledger>,
    effects: &AtomicUsize,
    method: &'static str,
    key: Option<IdemKey>,
    effect: F,
) -> Result<Reply, HandlerError>
where
    F: Future<Output = Result<Value, Failure>>,
{
    let Some(key) = key else {
        effects.fetch_add(1, Ordering::SeqCst);
        return match effect.await {
            Ok(v) => {
                let t = target_of(&v);
                Ok(Reply::new(v).target(t))
            }
            Err(Failure::NoEffect(e)) => Err(e.into()),
            Err(Failure::Unknown) => Err(HandlerError::Ambiguous),
        };
    };
    let IdemKey {
        key,
        fingerprint: fp,
    } = key;
    let (k, l) = (key.clone(), Arc::clone(ledger));
    let claim = tokio::task::spawn_blocking(move || l.claim_bound(method, &k, &fp))
        .await
        .map_err(|_| HandlerError::from(ApiError::internal()))?
        .map_err(|e| {
            HandlerError::from(if e.kind() == std::io::ErrorKind::StorageFull {
                ApiError::limit("too many keyed calls have an unknown outcome; check them and wait")
                    .with_retry_after_ms(60_000)
            } else {
                ApiError::unavailable()
            })
        })?;
    match claim {
        Claim::Done(mut v) => {
            if let Some(o) = v.as_object_mut() {
                o.insert("idempotent_replay".into(), Value::Bool(true));
            }
            let t = target_of(&v);
            return Ok(Reply::new(v).target(t));
        }
        Claim::Unknown => return Err(HandlerError::Ambiguous),
        Claim::Mismatch => return Err(ApiError::idempotency_mismatch().into()),
        Claim::Fresh => {}
    }
    effects.fetch_add(1, Ordering::SeqCst);
    let outcome = effect.await;
    let l = Arc::clone(ledger);
    match outcome {
        Ok(v) => {
            let stored = v.clone();
            // A failed write leaves the intent: a retry then reports an unknown outcome
            // instead of running the effect again.
            let _ = tokio::task::spawn_blocking(move || l.finish(method, &key, &stored)).await;
            let t = target_of(&v);
            Ok(Reply::new(v).target(t))
        }
        Err(Failure::NoEffect(e)) => {
            let _ = tokio::task::spawn_blocking(move || l.release(method, &key)).await;
            Err(e.into())
        }
        Err(Failure::Unknown) => Err(HandlerError::Ambiguous),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::target_of;

    /// A mapping that would make the audit target longer than 128 characters
    /// falls back to the flow id alone; a short one is recorded whole.
    #[test]
    fn audit_target_of_a_rename_falls_back_over_128_bytes() {
        let flow = "f".repeat(64);
        let (alias, host) = ("a".repeat(30), "h".repeat(30));
        let short =
            json!({"flow_id": flow, "renamed_connections": [{"alias": "shop", "host": "shop2"}]});
        assert_eq!(target_of(&short), format!("{flow}:shop:shop2"));
        // 64 + 2 x (1 + 30 + 1 + 30) = 188 bytes: over the limit.
        let long = json!({"flow_id": flow, "renamed_connections": [
            {"alias": alias, "host": host}, {"alias": alias, "host": host}]});
        assert_eq!(target_of(&long), flow);
        // Exactly 128 bytes is kept; 129 falls back to the flow id.
        let edge = json!({"flow_id": flow, "renamed_connections": [
            {"alias": "a".repeat(31), "host": "h".repeat(31)}]});
        assert_eq!(target_of(&edge).len(), 128);
        let over = json!({"flow_id": flow, "renamed_connections": [
            {"alias": "a".repeat(32), "host": "h".repeat(31)}]});
        assert_eq!(target_of(&over), flow);
    }
}
