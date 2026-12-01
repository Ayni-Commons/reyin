//! The `hooks.*` control methods (F5 section 7.4): `hooks.status`,
//! `hooks.check_secret`, `hooks.deliveries`, `hooks.purge` and `hooks.poll_now`.
//!
//! None returns a secret value, a path token, a body or a header. `hooks.status` shows
//! counters and the token fingerprint; `hooks.check_secret` shows whether a secret is
//! readable and how many values it holds, and drops the listener's cached secrets so a
//! rotated secret is used at once (HK-I12); `hooks.deliveries` lists metadata only (the store's
//! listing type has no body or header field); `hooks.purge` clears bodies and nothing else
//! (rows and dedupe keys stay; a pending delivery is dropped, so that order will not print) and runs once per idempotency key. `hooks.poll_now` asks the poller of a
//! connection and topic for one run now (coalesced, rate limited, deduped by its key);
//! `hooks.status` shows each connection's pollers (state and error class only).

use std::sync::Arc;

use reyin_hooks::secrets::SecretStoreError;
use reyin_hooks::types::ConnectionId;
use serde_json::{Value, json};

use reyin_hooks::inbound::{
    DeliveryFilter, DeliveryState, DeliveryStore as _, DeliverySummary, DropReason, MAX_LIST_ROWS,
};
use reyin_hooks::types::Topic;

use crate::api::{
    ApiError, BoxFuture, Call, Field, Handler, HandlerError, Idem, Kind, MethodSpec, Registry,
    RegistryError, Reply,
};
use crate::automation::{Automation, secret_name};
use crate::effects::{Failure, run_once};
use crate::pollers::PollNowError;

const NONE: &[Field] = &[];
const CHECK: &[Field] = &[Field::required("connection", Kind::Str(64))];
const DELIVERIES: &[Field] = &[
    Field::required("connection", Kind::Str(64)),
    Field::optional("topic", Kind::Str(128)),
    Field::optional("states", Kind::Array(8)),
    Field::optional("cursor", Kind::Str(20)),
    Field::optional("limit", Kind::Int(1, 1000)),
];
const POLL_NOW: &[Field] = &[
    Field::required("connection", Kind::Str(64)),
    Field::required("topic", Kind::Str(128)),
];
/// `before` is Unix seconds (year 2100 at most).
const PURGE: &[Field] = &[
    Field::optional("connection", Kind::Str(64)),
    Field::optional("before", Kind::Int(0, 4_102_444_800)),
];

macro_rules! handler {
    ($a:expr, $f:path) => {{
        let a = Arc::clone($a);
        let h: Handler = Arc::new(
            move |call: Call| -> BoxFuture<Result<Reply, HandlerError>> {
                let a = Arc::clone(&a);
                Box::pin(async move { $f(a, call).await })
            },
        );
        h
    }};
}

/// Registers the methods of this module.
///
/// # Errors
/// A [`RegistryError`] when a name is taken.
pub fn register(registry: &mut Registry, a: &Arc<Automation>) -> Result<(), RegistryError> {
    registry.register(
        MethodSpec {
            name: "hooks.status",
            mutating: false,
            idem: Idem::None,
            fields: NONE,
        },
        handler!(a, status),
    )?;
    registry.register(
        MethodSpec {
            name: "hooks.check_secret",
            mutating: false,
            idem: Idem::None,
            fields: CHECK,
        },
        handler!(a, check_secret),
    )?;
    registry.register(
        MethodSpec {
            name: "hooks.deliveries",
            mutating: false,
            idem: Idem::None,
            fields: DELIVERIES,
        },
        handler!(a, deliveries),
    )?;
    registry.register(
        MethodSpec {
            name: "hooks.purge",
            mutating: true,
            idem: Idem::Required,
            fields: PURGE,
        },
        handler!(a, purge),
    )?;
    registry.register(
        MethodSpec {
            name: "hooks.poll_now",
            mutating: true,
            idem: Idem::Accepts,
            fields: POLL_NOW,
        },
        handler!(a, poll_now),
    )
}

/// The most pending rows `hooks.status` scans to count `queue_depth` (across all connections).
pub(crate) const PENDING_SCAN_CAP: usize = 1024;

/// The outcome of the pending scan: its rows, whether the counts are a lower bound (the scan
/// returned `PENDING_SCAN_CAP` rows, or failed and counted nothing) and whether it failed.
fn pending_scan<T, E>(read: Result<Vec<T>, E>) -> (Vec<T>, bool, bool) {
    match read {
        Ok(rows) => {
            let capped = rows.len() >= PENDING_SCAN_CAP;
            (rows, capped, false)
        }
        Err(_) => (Vec::new(), true, true),
    }
}

/// `hooks.status` warns when the listener's certificate has fewer days left than this.
const TLS_WARN_DAYS: i64 = 14;

/// The `rejected` object of `hooks.status`: one member per request class that has a count, keyed by
/// the snake-case name of the class (`auth`, `not_found`, `method_not_allowed`, `hygiene`,
/// `content_type`, `body_too_large`, `bad_request`, `timeout`, `rate_limited`, `unavailable`). The
/// keys are part of the control API (section 7.4) and the editor reads them by name; the test
/// `hooks_status_rejected_keys_are_pinned` keeps the three in step.
fn rejected_object(
    counts: &std::collections::BTreeMap<reyin_hooks::inbound::RejectClass, u64>,
) -> serde_json::Map<String, Value> {
    counts
        .iter()
        .map(|(k, v)| (snake(&format!("{k:?}")), json!(v)))
        .collect()
}

fn snake(debug: &str) -> String {
    let mut out = String::new();
    for (i, c) in debug.chars().enumerate() {
        if c.is_ascii_uppercase() {
            if i > 0 {
                out.push('_');
            }
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

/// How long before its expiry a held delivery is reported: a quarter of the body retention,
/// at most one hour.
fn expiry_window(retention: std::time::Duration) -> std::time::Duration {
    (retention / 4).min(std::time::Duration::from_secs(3600))
}

async fn status(a: Arc<Automation>, _call: Call) -> Result<Reply, HandlerError> {
    let Some(l) = &a.listener else {
        return Err(ApiError::assigned(-32070, "no connection is configured").into());
    };
    let st = l.status();
    // Pending rows per connection (the queue the hand-off has not taken yet).
    let mut depth: std::collections::BTreeMap<String, u64> = std::collections::BTreeMap::new();
    // At most `PENDING_SCAN_CAP` pending rows are scanned across all connections. When the scan
    // returns that many rows it may have stopped early, so the rows it did not read can belong to
    // any connection: every connection's `queue_depth` is then a lower bound and the reply marks
    // each one `queue_depth_capped: true` (including a connection counted at zero). Below the cap
    // the scan read every pending row and every count is exact (`queue_depth_capped: false`).
    // A scan that fails counts nothing: every connection is marked capped at zero (not counted)
    // and a warning says so, never an exact 0.
    // Pending rows the retention sweep will expire (and drop without a run) within the
    // warning window: a pause or a quarantine that outlasts the body retention loses them.
    let mut expiring: std::collections::BTreeMap<String, u64> = std::collections::BTreeMap::new();
    let retention = a.retention.body_retention;
    let window = expiry_window(retention);
    let capped;
    let read_failed;
    {
        use reyin_hooks::inbound::DeliveryStore as _;
        let now = std::time::SystemTime::now();
        let rows;
        (rows, capped, read_failed) = pending_scan(a.deliveries.pending(PENDING_SCAN_CAP).await);
        for row in rows {
            let name = row.delivery.connection.as_str().to_owned();
            // Expires at `received_at + retention`; counted from `window` before that.
            if now
                >= row
                    .delivery
                    .received_at
                    .checked_add(retention.saturating_sub(window))
                    .unwrap_or(now)
            {
                *expiring.entry(name.clone()).or_default() += 1;
            }
            *depth.entry(name).or_default() += 1;
        }
    }
    let mut connections = Vec::new();
    for (id, c) in &st.connections {
        let rejected = rejected_object(&c.rejected);
        connections.push(json!({
            "connection": id.as_str(),
            "last_verified_at": c.last_verified
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs()),
            "accepted": c.accepted,
            "duplicate": c.duplicate,
            "rejected": rejected,
            "secret_ok": a.secret_present(id.as_str()).await,
            "queue_depth": depth.get(id.as_str()).copied().unwrap_or(0),
            "queue_depth_capped": capped,
            "expiring_soon": expiring.get(id.as_str()).copied().unwrap_or(0),
            "clock_skew_ms": c.last_skew_secs.map(|s| s.saturating_mul(1000)),
            "polling": a.pollers.status(id.as_str()),
            "credential": a.pollers.credential(id.as_str()),
        }));
    }
    let mut warnings: Vec<String> = Vec::new();
    if read_failed {
        warnings.push(
            "the pending queue could not be read, so the pending counts are not known".to_owned(),
        );
    }
    let held_expiring: u64 = expiring.values().sum();
    if held_expiring > 0 {
        warnings.push(format!(
            "{held_expiring} pending deliveries will expire within {} minutes and are then dropped \
             without a run; a pause, a quarantine, a disabled flow or a busy engine holds them: \
             fix that before then",
            window.as_secs() / 60
        ));
    }
    for id in a
        .reenable_failed
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
    {
        warnings.push(format!(
            "flow {id} was stored but could not be enabled again, so it is disabled and drops \
             deliveries; enable it with flow.set_enabled"
        ));
    }
    if let Some(not_after) = l.tls_not_after() {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
        let days = not_after.saturating_sub(now).div_euclid(86_400);
        if not_after <= now {
            warnings.push(
                "the TLS certificate of the listener has expired; renew it and restart reyind"
                    .to_owned(),
            );
        } else if days < TLS_WARN_DAYS {
            warnings.push(format!(
                "the TLS certificate of the listener expires in {days} days; the files are read \
                 once at start, so renew it and restart reyind"
            ));
        }
    }
    Ok(Reply::new(json!({
        "listener": {
            "state": "listening",
            "bind": l.local_addr().map(|s| s.to_string()),
            "tls": l.tls_enabled(),
            "tls_not_after": l.tls_not_after(),
            "allow_non_loopback": l.allow_non_loopback(),
        },
        "connections": connections,
        "held_expiring": held_expiring,
        "expiring_window_secs": window.as_secs(),
        "open_connections": st.open_connections,
        "connections_refused": st.connections_refused,
        "tls_handshake_failures": st.tls_handshake_failures,
        "warnings": warnings,
    })))
}

async fn check_secret(a: Arc<Automation>, call: Call) -> Result<Reply, HandlerError> {
    let name = call
        .params
        .get("connection")
        .and_then(Value::as_str)
        .unwrap_or("");
    if a.host.connection(name).is_none() {
        return Err(ApiError::not_found().into());
    }
    let (Some(cat), Ok(id), Some(sref)) = (
        &a.catalog,
        ConnectionId::parse(name),
        reyin_flow::SecretRef::parse(&secret_name(name)),
    ) else {
        return Err(ApiError::assigned(-32070, "no secrets are configured").into());
    };
    use reyin_hooks::secrets::SecretSetStore as _;
    // The operator is about to rely on the answer: the listener must not keep serving a
    // value (or a failure) it cached before the secret changed (HK-I12).
    if let Some(l) = &a.listener {
        l.invalidate_secrets().await;
    }
    // A poller paused on a rejected credential starts again: the owner is replacing it.
    a.pollers.resume_connection(name);
    match cat.for_connection(id).get_set(&sref).await {
        Ok(set) => Ok(Reply::new(json!({"resolvable": true, "values": set.len()})).target(name)),
        Err(SecretStoreError::NotFound) => {
            Err(ApiError::assigned(-32071, "the secret is not set").into())
        }
        Err(_) => Ok(Reply::new(json!({"resolvable": false, "values": 0})).target(name)),
    }
}

/// The listing text of a state: `pending`, `handed_off`, `done` or `dropped_<reason>`.
fn state_name(s: DeliveryState) -> String {
    match s {
        DeliveryState::Pending => "pending".into(),
        DeliveryState::HandedOff => "handed_off".into(),
        DeliveryState::Done => "done".into(),
        DeliveryState::Dropped(r) => format!("dropped_{}", snake(&format!("{r:?}"))),
        _ => "unknown".into(),
    }
}

const REASONS: [DropReason; 7] = [
    DropReason::Disabled,
    DropReason::NoFlow,
    DropReason::BadPayload,
    DropReason::UnknownConnection,
    DropReason::Operator,
    DropReason::Quarantined,
    DropReason::Expired,
];

/// The states a filter word selects: a state name, or `dropped` for every drop reason.
fn states_of(word: &str) -> Option<Vec<DeliveryState>> {
    match word {
        "dropped" => Some(REASONS.iter().map(|r| DeliveryState::Dropped(*r)).collect()),
        "pending" => Some(vec![DeliveryState::Pending]),
        "handed_off" => Some(vec![DeliveryState::HandedOff]),
        "done" => Some(vec![DeliveryState::Done]),
        _ => REASONS
            .iter()
            .find(|r| state_name(DeliveryState::Dropped(**r)) == word)
            .map(|r| vec![DeliveryState::Dropped(*r)]),
    }
}

fn row_json(d: &DeliverySummary) -> Value {
    let secs = d
        .received_at
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |t| t.as_secs());
    json!({
        "delivery_id": d.delivery_id,
        "topic": d.topic.as_str(),
        "received_at": secs,
        "state": state_name(d.state),
        "body_bytes": d.body_bytes,
        "body_sha256": d.body_sha256.iter().map(|b| format!("{b:02x}")).collect::<String>(),
    })
}

async fn deliveries(a: Arc<Automation>, call: Call) -> Result<Reply, HandlerError> {
    let name = call
        .params
        .get("connection")
        .and_then(Value::as_str)
        .unwrap_or("");
    let known = a.host.connection(name).is_some();
    let invalid = |f: &str| ApiError::param(f, "invalid", "not a valid value");
    // An unknown name does the same store work as a known one (with a fixed placeholder), so
    // the answer time does not tell a configured name from a free one.
    let id = ConnectionId::parse(if known { name } else { "unknown" })
        .or_else(|_| ConnectionId::parse("unknown"))
        .map_err(|_| ApiError::internal())?;
    let mut filter = DeliveryFilter::new(id);
    if let Some(t) = call.params.get("topic").and_then(Value::as_str) {
        filter = filter.topic(Topic::parse(t).map_err(|_| invalid("topic"))?);
    }
    if let Some(words) = call.params.get("states").and_then(Value::as_array) {
        let mut states = Vec::new();
        for w in words {
            let set = w
                .as_str()
                .and_then(states_of)
                .ok_or_else(|| invalid("states"))?;
            states.extend(set);
        }
        filter = filter.states(states);
    }
    if let Some(c) = call.params.get("cursor").and_then(Value::as_str) {
        filter = filter.below(c.parse::<u64>().map_err(|_| ApiError::not_found())?);
    }
    let limit = call
        .params
        .get("limit")
        .and_then(Value::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(50)
        .min(MAX_LIST_ROWS);
    // One more than asked: its presence says there is a next page.
    let mut rows = a
        .deliveries
        .list(&filter.limit(limit + 1))
        .await
        .map_err(|_| ApiError::unavailable())?;
    if !known {
        return Err(ApiError::not_found().into());
    }
    let limit = limit.max(1);
    let next = (rows.len() > limit).then(|| rows[limit - 1].row.to_string());
    rows.truncate(limit);
    let list: Vec<Value> = rows.iter().map(row_json).collect();
    Ok(Reply::new(json!({"deliveries": list, "next_cursor": next})).target(name))
}

async fn purge(a: Arc<Automation>, call: Call) -> Result<Reply, HandlerError> {
    let name = call.params.get("connection").and_then(Value::as_str);
    let conn = match name {
        None => None,
        Some(n) if a.host.connection(n).is_some() => ConnectionId::parse(n).ok(),
        Some(_) => return Err(ApiError::not_found().into()),
    };
    let before = call
        .params
        .get("before")
        .and_then(Value::as_u64)
        .map_or_else(std::time::SystemTime::now, |s| {
            std::time::UNIX_EPOCH + std::time::Duration::from_secs(s)
        });
    let key = call.ctx.idem_key();
    let a2 = Arc::clone(&a);
    let target = name.map(str::to_owned);
    run_once(&a.ledger, &a.effects, "hooks.purge", key, async move {
        // The error may come after some bodies went: the outcome is unknown, never "no effect".
        let n = a2
            .deliveries
            .purge_bodies_of(conn.as_ref(), before)
            .await
            .map_err(|_| Failure::Unknown)?;
        // `purged`: bodies cleared. `dropped`: of those, pending deliveries that will not run.
        let mut out = json!({"purged": n.bodies, "dropped": n.dropped});
        // The audit target is the connection, or `:all` (not a valid connection name).
        out["connection"] = json!(target.unwrap_or_else(|| ":all".to_owned()));
        Ok(out)
    })
    .await
}

async fn poll_now(a: Arc<Automation>, call: Call) -> Result<Reply, HandlerError> {
    let name = call
        .params
        .get("connection")
        .and_then(Value::as_str)
        .unwrap_or("");
    let topic = call
        .params
        .get("topic")
        .and_then(Value::as_str)
        .unwrap_or("");
    if a.host.connection(name).is_none() {
        return Err(ApiError::not_found().into());
    }
    let key = call.ctx.idem_key();
    let a2 = Arc::clone(&a);
    let (conn, topic) = (name.to_owned(), topic.to_owned());
    run_once(&a.ledger, &a.effects, "hooks.poll_now", key, async move {
        match a2.pollers.poll_now(&conn, &topic) {
            Ok(id) => Ok(json!({"started": true, "poll_id": id, "connection": conn})),
            Err(PollNowError::NotFound) => Err(Failure::NoEffect(ApiError::not_found())),
            Err(PollNowError::Unavailable) => Err(Failure::NoEffect(ApiError::assigned(
                -32070,
                "the poller is not running (paused, quarantined or its secret is missing)",
            ))),
            Err(PollNowError::RateLimited { retry_after_ms }) => Err(Failure::NoEffect(
                ApiError::assigned(-32051, "a poll of this connection ran a moment ago")
                    .with_retry_after_ms(retry_after_ms),
            )),
        }
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::rejected_object;
    use reyin_hooks::inbound::RejectClass;
    use std::collections::{BTreeMap, BTreeSet};

    /// Every request class and the key it has in `hooks.status`. A class added to `RejectClass` is
    /// not in this list until someone adds it here, to the spec (control API 7.4) and to the editor
    /// (`REJECTED_KEYS` of `reyin-editor-core`); the source scan below fails first.
    const PINNED: [(RejectClass, &str); 10] = [
        (RejectClass::Auth, "auth"),
        (RejectClass::NotFound, "not_found"),
        (RejectClass::MethodNotAllowed, "method_not_allowed"),
        (RejectClass::Hygiene, "hygiene"),
        (RejectClass::ContentType, "content_type"),
        (RejectClass::BodyTooLarge, "body_too_large"),
        (RejectClass::BadRequest, "bad_request"),
        (RejectClass::Timeout, "timeout"),
        (RejectClass::RateLimited, "rate_limited"),
        (RejectClass::Unavailable, "unavailable"),
    ];

    /// The keys `hooks.status` writes are exactly the pinned ones, for each class on its own and
    /// all together; and the pinned set is the whole enum (read from its source), the key list of
    /// the spec row and the key list of the editor.
    #[test]
    fn hooks_status_rejected_keys_are_pinned() {
        let all: BTreeMap<RejectClass, u64> = PINNED.iter().map(|(c, _)| (*c, 1)).collect();
        let written = rejected_object(&all);
        let keys: BTreeSet<&str> = written.keys().map(String::as_str).collect();
        let pinned: BTreeSet<&str> = PINNED.iter().map(|(_, k)| *k).collect();
        assert_eq!(keys, pinned);
        for (class, key) in PINNED {
            let one = rejected_object(&BTreeMap::from([(class, 3)]));
            assert_eq!(one.len(), 1);
            assert_eq!(one[key], 3, "{class:?}");
        }
        // The enum in the source has no variant that is missing here.
        let source = include_str!("../../../crates/reyin-hooks/src/inbound/status.rs");
        let start = source.find("pub enum RejectClass {").expect("the enum");
        let body = &source[start..start + source[start..].find("\n}\n").expect("its end")];
        let variants: BTreeSet<String> = body
            .lines()
            .map(str::trim)
            .filter(|l| l.ends_with(',') && !l.starts_with("//") && !l.contains(' '))
            .map(|l| l.trim_end_matches(',').to_owned())
            .collect();
        let pinned_variants: BTreeSet<String> =
            PINNED.iter().map(|(c, _)| format!("{c:?}")).collect();
        assert_eq!(variants, pinned_variants, "a class was added or removed");
        // The spec names every key in the `hooks.status` row of section 7.4.
        // The specification is not in every checkout (source snapshots leave it out).
        let spec_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../docs/standards/control-api.md");
        if let Ok(spec) = std::fs::read_to_string(spec_path) {
            let row = spec
                .lines()
                .find(|l| l.starts_with("| `hooks.status` |"))
                .expect("the hooks.status row");
            for key in &pinned {
                assert!(
                    row.contains(&format!("{key} (")),
                    "the spec row lacks {key}"
                );
            }
        }
        // The editor reads the same keys.
        let editor =
            include_str!("../../../crates/reyin-editor-core/src/screens/automation/hub.rs");
        for key in &pinned {
            assert!(
                editor.contains(&format!("\"{key}\"")),
                "the editor lacks \"{key}\""
            );
        }
    }
}

#[cfg(test)]
mod pending_scan_tests {
    use super::{PENDING_SCAN_CAP, pending_scan};

    #[test]
    fn exact_below_the_cap_capped_at_it_and_unknown_on_a_failed_read() {
        let below: Result<Vec<u8>, ()> = Ok(vec![0; PENDING_SCAN_CAP - 1]);
        let (rows, capped, failed) = pending_scan(below);
        assert_eq!(
            (rows.len(), capped, failed),
            (PENDING_SCAN_CAP - 1, false, false)
        );
        let at: Result<Vec<u8>, ()> = Ok(vec![0; PENDING_SCAN_CAP]);
        let (rows, capped, failed) = pending_scan(at);
        assert_eq!(
            (rows.len(), capped, failed),
            (PENDING_SCAN_CAP, true, false)
        );
        let err: Result<Vec<u8>, &str> = Err("store down");
        let (rows, capped, failed) = pending_scan(err);
        assert_eq!((rows.len(), capped, failed), (0, true, true));
    }
}
