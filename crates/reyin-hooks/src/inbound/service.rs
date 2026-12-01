//! The request pipeline (webhook-delivery section 1, HK-I5).
//!
//! Cheapest check first; the first failure stops the pipeline and sends the reply of
//! webhook-delivery section 5:
//!
//! 1. method and path (404, 405);
//! 2. `Origin` and `Host` hygiene (403);
//! 3. source penalty, source rate and open requests (429);
//! 4. route rate, by the name in the path whether or not it exists (429);
//! 5. `Content-Length` (413), `Content-Encoding` and `Content-Type` (415);
//! 6. the path token of a hint route (404, constant time);
//! 7. the body is read under the size cap and the deadline (always, so the work does not
//!    depend on whether the connection exists);
//! 8. the secret set from the zeroizing cache, then the signature (401);
//! 9. topic, dedupe key, durable accept (503 only before a row exists), reply 200.
//!
//! Every failure of step 6 to 8 that is not a size, rate or content-type rejection ends in
//! one reply, built by one function, so the bytes are the same for every cause (WH-13).

use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bytes::{Bytes, BytesMut};
use hmac::{Hmac, Mac};
use http::{HeaderMap, Method, Response, header};
use http_body_util::{BodyExt as _, Full};
use hyper::Request;
use hyper::body::Incoming;
use ipnet::IpNet;
use reyin_flow::Clock;
use sha2::{Digest, Sha256};
use tokio::time::Instant;

use super::config::{
    DEFAULT_TOPIC, Exposure, InboundConfig, InboundLimits, PathToken, Retention, RouteAuth,
    RouteConfig, is_token_text,
};
use super::limits::{
    Bucket, InflightGuard, Limited, RouteLimiter, SourceParams, SourceTable, source_from,
};
use super::status::{ConnectionStatus, InboundStatus, RejectClass};
use super::store::{
    AcceptContext, Accepted, DeliveryKind, DeliveryStore, InboundDelivery, StoreError,
};
use crate::dedupe::DedupeKey;
use crate::secrets::{SecretCache, SecretSetStore};
use crate::types::{ConnectionId, Topic};
use crate::verify::{HeaderView, verify};

/// Allowance for the work after the request was read (the store, the secret read).
pub(crate) const PROCESSING_ALLOWANCE: Duration = Duration::from_secs(20);

type Resp = Response<Full<Bytes>>;

/// What the listener knows about one open connection.
pub(crate) struct ConnCtx {
    /// The TCP peer; `None` for a Unix socket.
    pub peer: Option<IpAddr>,
    /// When the connection was accepted (the read deadline counts from here).
    pub started: Instant,
    /// The per-source count held for the TCP peer of a direct listener.
    pub held: Option<InflightGuard>,
}

struct RouteRt {
    cfg: RouteConfig,
}

#[derive(Default)]
struct StatusInner {
    connections: HashMap<ConnectionId, ConnectionStatus>,
    unmatched: std::collections::BTreeMap<RejectClass, u64>,
}

/// The state shared by every connection.
pub(crate) struct Shared {
    pub limits: InboundLimits,
    pub retention: Retention,
    retry_after: Duration,
    routes: HashMap<String, RouteRt>,
    content_types: HashSet<String>,
    allowed_hosts: Vec<String>,
    exposure: Exposure,
    trusted: Vec<IpNet>,
    source_header: Option<String>,
    pub(crate) secrets: SecretCache,
    pub store: Arc<dyn DeliveryStore>,
    pub clock: Arc<dyn Clock>,
    pub sources: Arc<Mutex<SourceTable>>,
    route_limiter: Mutex<RouteLimiter>,
    pub conn_bucket: Mutex<Bucket>,
    status: Mutex<StatusInner>,
    pub shutting_down: AtomicBool,
    pub open_connections: AtomicU64,
    pub refused_connections: AtomicU64,
    pub tls_handshake_failures: AtomicU64,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shared {
    pub fn new(
        config: &InboundConfig,
        allowed_hosts: Vec<String>,
        secrets: Arc<dyn SecretSetStore>,
        store: Arc<dyn DeliveryStore>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        let l = &config.limits;
        let now = clock.monotonic();
        let mut content_types: HashSet<String> = HashSet::new();
        content_types.insert("application/json".to_owned());
        let mut routes = HashMap::new();
        let mut status = StatusInner::default();
        for r in &config.routes {
            content_types.extend(r.content_types.iter().cloned());
            let mut st = ConnectionStatus::default();
            if let RouteAuth::Hint { token } = &r.auth {
                st.token_fingerprint = Some(token.fingerprint().to_owned());
            }
            status.connections.insert(r.connection.clone(), st);
            routes.insert(r.connection.as_str().to_owned(), RouteRt { cfg: r.clone() });
        }
        Self {
            limits: l.clone(),
            retention: config.retention.clone(),
            retry_after: config.retry_after,
            routes,
            content_types,
            allowed_hosts,
            exposure: config.exposure,
            trusted: config.trusted_proxies.clone(),
            source_header: config
                .source_ip_header
                .as_ref()
                .map(|h| h.to_ascii_lowercase()),
            secrets: SecretCache::new(secrets, Arc::clone(&clock), config.secret_refresh),
            store,
            clock,
            sources: Arc::new(Mutex::new(SourceTable::new(
                SourceParams {
                    rate: f64::from(l.source_rate_per_sec),
                    burst: l.source_burst,
                    per_source: l.per_source_connections,
                    fail_threshold: l.auth_fail_threshold,
                    fail_window: l.auth_fail_window,
                    penalty: l.auth_fail_penalty,
                },
                l.source_table_size,
            ))),
            route_limiter: Mutex::new(RouteLimiter::new(l.route_rate_per_min, l.route_burst)),
            conn_bucket: Mutex::new(Bucket::full(l.connection_burst, now)),
            status: Mutex::new(status),
            shutting_down: AtomicBool::new(false),
            open_connections: AtomicU64::new(0),
            refused_connections: AtomicU64::new(0),
            tls_handshake_failures: AtomicU64::new(0),
        }
    }

    pub fn snapshot(&self) -> InboundStatus {
        let st = lock(&self.status);
        InboundStatus {
            connections: st
                .connections
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
            unmatched_rejected: st.unmatched.clone(),
            open_connections: usize::try_from(self.open_connections.load(Ordering::Relaxed))
                .unwrap_or(usize::MAX),
            connections_refused: self.refused_connections.load(Ordering::Relaxed),
            tls_handshake_failures: self.tls_handshake_failures.load(Ordering::Relaxed),
        }
    }

    /// Whether the source of a direct connection is the TCP peer (HK-I8).
    pub fn counts_peer_at_accept(&self) -> bool {
        self.exposure == Exposure::Direct
    }

    fn wall_now(&self) -> SystemTime {
        let ms = u64::try_from(self.clock.now().as_millis()).unwrap_or(0);
        UNIX_EPOCH + Duration::from_millis(ms)
    }

    fn count(&self, route: Option<&ConnectionId>, class: RejectClass) {
        let mut st = lock(&self.status);
        let map = match route.and_then(|c| st.connections.get_mut(c)) {
            Some(c) => &mut c.rejected,
            None => &mut st.unmatched,
        };
        *map.entry(class).or_insert(0) += 1;
    }

    fn host_allowed(&self, headers: &HeaderMap) -> bool {
        let mut it = headers.get_all(header::HOST).iter();
        let (Some(v), None) = (it.next(), it.next()) else {
            return false;
        };
        let Ok(v) = v.to_str() else {
            return false;
        };
        let v = v.to_ascii_lowercase();
        let bare = strip_port(&v);
        self.allowed_hosts.iter().any(|e| {
            let e = e.to_ascii_lowercase();
            e == v || (strip_port(&e) == e && e == bare)
        })
    }

    fn source_of(&self, ctx: &ConnCtx, headers: &HeaderMap) -> Option<IpAddr> {
        match self.exposure {
            Exposure::Local => None,
            Exposure::Direct => ctx.peer.map(|p| p.to_canonical()),
            _ => {
                let lines: Vec<&[u8]> = self
                    .source_header
                    .as_deref()
                    .map(|n| headers.get_all(n).iter().map(|v| v.as_bytes()).collect())
                    .unwrap_or_default();
                source_from(ctx.peer, &lines, &self.trusted, ctx.peer.is_none(), true)
            }
        }
    }
}

fn strip_port(h: &str) -> &str {
    if let Some(rest) = h.strip_prefix('[') {
        return rest.find(']').map_or(h, |i| &h[..i + 2]);
    }
    match h.rsplit_once(':') {
        Some((a, b)) if !a.contains(':') && b.bytes().all(|c| c.is_ascii_digit()) => a,
        _ => h,
    }
}

// ---- replies ---------------------------------------------------------------------------------

fn reply(status: u16, extra: &[(&'static str, String)]) -> Resp {
    let mut b = Response::builder()
        .status(status)
        .header(header::CONNECTION, "close");
    for (k, v) in extra {
        b = b.header(*k, v.as_str());
    }
    b.body(Full::new(Bytes::new()))
        .unwrap_or_else(|_| Response::new(Full::new(Bytes::new())))
}

/// The one reply of every authentication failure (WH-13): same status, headers and body.
fn uniform_401() -> Resp {
    reply(401, &[])
}

fn uniform_404() -> Resp {
    reply(404, &[])
}

fn retry_after(d: Duration) -> (&'static str, String) {
    ("retry-after", d.as_secs().max(1).to_string())
}

fn accepted_reply(delivery_id: &str) -> Resp {
    let body = format!("{{\"delivery_id\":\"{delivery_id}\"}}");
    Response::builder()
        .status(200)
        .header(header::CONNECTION, "close")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from(body)))
        .unwrap_or_else(|_| Response::new(Full::new(Bytes::new())))
}

// ---- path ------------------------------------------------------------------------------------

enum Target<'a> {
    Health,
    Hook {
        name: &'a str,
        token: Option<&'a str>,
    },
    Other,
}

fn parse_path(path: &str) -> Target<'_> {
    if path == "/healthz" {
        return Target::Health;
    }
    let Some(rest) = path.strip_prefix("/hooks/") else {
        return Target::Other;
    };
    let mut parts = rest.split('/');
    let (Some(name), token, None) = (parts.next(), parts.next(), parts.next()) else {
        return Target::Other;
    };
    if ConnectionId::parse(name).is_err() {
        return Target::Other;
    }
    match token {
        None => Target::Hook { name, token: None },
        Some(t) if is_token_text(t) => Target::Hook {
            name,
            token: Some(t),
        },
        Some(_) => Target::Other,
    }
}

// ---- body ------------------------------------------------------------------------------------

enum BodyError {
    TooLarge,
    Timeout,
    Malformed,
}

async fn read_body(mut body: Incoming, max: usize, deadline: Instant) -> Result<Bytes, BodyError> {
    let mut buf = BytesMut::new();
    loop {
        let frame = match tokio::time::timeout_at(deadline, body.frame()).await {
            Err(_) => return Err(BodyError::Timeout),
            Ok(f) => f,
        };
        match frame {
            None => return Ok(buf.freeze()),
            Some(Err(_)) => return Err(BodyError::Malformed),
            Some(Ok(f)) => {
                if let Ok(data) = f.into_data() {
                    if data.len() > max.saturating_sub(buf.len()) {
                        return Err(BodyError::TooLarge);
                    }
                    buf.extend_from_slice(&data);
                }
            }
        }
    }
}

fn media_type(v: &str) -> String {
    v.split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
}

/// Dummy MACs computed since start (the test probe reads it; see [`crate::probe`]).
pub(crate) static DUMMY_MACS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The number of MACs every failed authentication costs, whichever way it fails (a secret
/// set holds one or two values, so a real verification computes one or two).
const AUTH_MACS: usize = 2;

/// Work equal to a verification, for a request that has no real route or that failed before
/// its signature was computed: [`AUTH_MACS`] MACs over the body.
fn dummy_work(body: &[u8]) {
    dummy_work_after(body, 0);
}

/// The rest of [`AUTH_MACS`] after `computed` real ones, so every failure of a route that
/// exists and every failure of a name that does not cost the same time (WH-13: the answer
/// is byte-equal and so is the work; no timing oracle on connection names).
fn dummy_work_after(body: &[u8], computed: usize) {
    for _ in computed..AUTH_MACS {
        DUMMY_MACS.fetch_add(1, Ordering::Relaxed);
        let mut m = <Hmac<Sha256> as Mac>::new_from_slice(&[0x5a; 32])
            .unwrap_or_else(|_| unreachable!("HMAC takes any key length"));
        m.update(body);
        let _ = std::hint::black_box(m.finalize().into_bytes());
    }
}

fn new_delivery_id() -> Option<String> {
    use std::fmt::Write as _;
    let mut raw = [0_u8; 16];
    getrandom::fill(&mut raw).ok()?;
    let mut s = String::with_capacity(36);
    s.push_str("dlv_");
    for b in raw {
        let _ = write!(s, "{b:02x}");
    }
    Some(s)
}

// ---- the pipeline ----------------------------------------------------------------------------

/// The cause of a failure, for the local log only. Never sent.
#[derive(Clone, Copy, Debug)]
enum Cause {
    UnknownRoute,
    TokenMismatch,
    NoSecret,
    BadHeaders,
    Verify(crate::verify::VerifyError),
    MissingTopic,
}

impl Cause {
    fn detail(self) -> String {
        match self {
            Self::Verify(e) => e.to_string(),
            _ => String::new(),
        }
    }

    const fn word(self) -> &'static str {
        match self {
            Self::UnknownRoute => "unknown_route_or_no_signature_route",
            Self::TokenMismatch => "path_token_mismatch",
            Self::NoSecret => "no_secret",
            Self::BadHeaders => "bad_headers",
            Self::Verify(_) => "verification_failed",
            Self::MissingTopic => "missing_or_bad_topic",
        }
    }
}

pub(crate) async fn handle(
    sh: Arc<Shared>,
    ctx: Arc<ConnCtx>,
    req: Request<Incoming>,
) -> Result<Resp, Infallible> {
    Ok(handle_inner(&sh, &ctx, req).await)
}

fn deny(sh: &Shared, route: Option<&ConnectionId>, class: RejectClass, resp: Resp) -> Resp {
    sh.count(route, class);
    tracing::debug!(target: "reyin_hooks::inbound", ?class, status = resp.status().as_u16(), "request refused");
    resp
}

fn limited(sh: &Shared, route: Option<&ConnectionId>, l: Limited) -> Resp {
    deny(
        sh,
        route,
        RejectClass::RateLimited,
        reply(429, &[retry_after(l.retry_after)]),
    )
}

/// An authentication failure: counted, logged by cause, penalised, and answered alike.
fn auth_fail(
    sh: &Shared,
    route: Option<&ConnectionId>,
    source: Option<IpAddr>,
    cause: Cause,
    resp: Resp,
) -> Resp {
    if let Some(ip) = source {
        lock(&sh.sources).record_auth_failure(ip, sh.clock.monotonic());
    }
    let class = if resp.status().as_u16() == 404 {
        RejectClass::NotFound
    } else {
        RejectClass::Auth
    };
    sh.count(route, class);
    tracing::debug!(target: "reyin_hooks::inbound", cause = cause.word(), detail = %cause.detail(), "authentication failed");
    resp
}

#[allow(clippy::too_many_lines)]
async fn handle_inner(sh: &Shared, ctx: &ConnCtx, req: Request<Incoming>) -> Resp {
    let (parts, body) = req.into_parts();

    // 1. Method and path.
    if parts.uri.authority().is_some() || parts.uri.scheme().is_some() {
        return deny(sh, None, RejectClass::BadRequest, reply(400, &[]));
    }
    let target = if parts.uri.query().is_some() {
        Target::Other
    } else {
        parse_path(parts.uri.path())
    };
    let name_token = match target {
        Target::Other => return deny(sh, None, RejectClass::NotFound, uniform_404()),
        Target::Health => {
            if parts.method != Method::GET {
                return deny(
                    sh,
                    None,
                    RejectClass::MethodNotAllowed,
                    reply(405, &[("allow", "GET".to_owned())]),
                );
            }
            None
        }
        Target::Hook { name, token } => {
            if parts.method != Method::POST {
                return deny(
                    sh,
                    None,
                    RejectClass::MethodNotAllowed,
                    reply(405, &[("allow", "POST".to_owned())]),
                );
            }
            Some((name, token))
        }
    };

    // 2. Hygiene.
    if parts.headers.contains_key(header::ORIGIN) || !sh.host_allowed(&parts.headers) {
        return deny(sh, None, RejectClass::Hygiene, reply(403, &[]));
    }
    if sh.shutting_down.load(Ordering::Relaxed) {
        return deny(
            sh,
            None,
            RejectClass::Unavailable,
            reply(503, &[retry_after(sh.retry_after)]),
        );
    }

    // 3. The source.
    let now = sh.clock.monotonic();
    let source = sh.source_of(ctx, &parts.headers);
    let mut _guard = None;
    if let Some(ip) = source {
        if let Err(l) = lock(&sh.sources).check(ip, now) {
            return limited(sh, None, l);
        }
        if ctx.held.is_none() {
            _guard = InflightGuard::try_new(&sh.sources, ip, now);
            if _guard.is_none() {
                return limited(
                    sh,
                    None,
                    Limited {
                        retry_after: Duration::from_secs(1),
                    },
                );
            }
        }
    }

    let Some((name, token)) = name_token else {
        return Response::builder()
            .status(200)
            .header(header::CONNECTION, "close")
            .body(Full::new(Bytes::new()))
            .unwrap_or_else(|_| Response::new(Full::new(Bytes::new())));
    };
    let route = sh.routes.get(name);
    let route_id = route.map(|r| &r.cfg.connection);

    // 4. The route rate before authentication. It is charged only for a path that carries a
    // token, for a hint route, a signed route and a name that is not configured alike, and
    // under a key of its own (`t:<name>`), so a flood of guesses neither reveals which names
    // exist (a bare path is never charged here: a known signed route is charged only after
    // its signature verified, HK-I8, and an unknown name would otherwise answer 429
    // where a known one answers 401) nor spends the budget of genuine signed deliveries.
    // Per-source limits answer the flood.
    if token.is_some()
        && let Err(l) = lock(&sh.route_limiter).take(&format!("t:{name}"), now)
    {
        return limited(sh, route_id, l);
    }

    // 5. Framing, encoding and type.
    let has_len = parts.headers.contains_key(header::CONTENT_LENGTH);
    if has_len {
        let mut it = parts.headers.get_all(header::CONTENT_LENGTH).iter();
        let declared = match (it.next(), it.next()) {
            (Some(v), None) => v.to_str().ok().and_then(|s| s.parse::<u64>().ok()),
            _ => None,
        };
        match declared {
            Some(n) if n <= sh.limits.max_body_bytes as u64 => {}
            Some(_) => {
                return deny(sh, route_id, RejectClass::BodyTooLarge, reply(413, &[]));
            }
            None => return deny(sh, route_id, RejectClass::BadRequest, reply(400, &[])),
        }
    }
    let encoded = parts
        .headers
        .get_all(header::CONTENT_ENCODING)
        .iter()
        .any(|v| {
            !v.to_str()
                .is_ok_and(|s| s.trim().eq_ignore_ascii_case("identity"))
        });
    let mut ct = parts.headers.get_all(header::CONTENT_TYPE).iter();
    let type_ok = match (ct.next(), ct.next()) {
        (Some(v), None) => v
            .to_str()
            .is_ok_and(|s| sh.content_types.contains(&media_type(s))),
        _ => false,
    };
    if encoded || !type_ok {
        return deny(sh, route_id, RejectClass::ContentType, reply(415, &[]));
    }

    // 6. The path token. A wrong token, and any token on a path that has no hint route, get
    // the same 404. The comparison is over digests, in constant time, and runs against a
    // dummy when there is no route.
    let hint_token: Option<&PathToken> = route.and_then(|r| match &r.cfg.auth {
        RouteAuth::Hint { token } => Some(token),
        RouteAuth::Signed { .. } => None,
    });
    if let Some(supplied) = token {
        let ok = match hint_token {
            Some(t) => t.matches(supplied),
            None => {
                PathToken::dummy_compare(supplied);
                false
            }
        };
        if !ok {
            return auth_fail(sh, route_id, source, Cause::TokenMismatch, uniform_404());
        }
    }

    // 7. The body, always.
    let deadline = ctx.started + sh.limits.read_deadline;
    let body = match read_body(body, sh.limits.max_body_bytes, deadline).await {
        Ok(b) => b,
        Err(BodyError::TooLarge) => {
            return deny(sh, route_id, RejectClass::BodyTooLarge, reply(413, &[]));
        }
        Err(BodyError::Timeout) => {
            return deny(sh, route_id, RejectClass::Timeout, reply(408, &[]));
        }
        Err(BodyError::Malformed) => {
            return deny(sh, route_id, RejectClass::BadRequest, reply(400, &[]));
        }
    };

    // The route to use: a signed route reached without a token, or a hint route reached with
    // its token. Everything else is the uniform 401.
    let Some(route) = route else {
        // The store work a known name costs, too (once per refresh interval, as for a name).
        sh.secrets.decoy().await;
        dummy_work(&body);
        return auth_fail(sh, None, source, Cause::UnknownRoute, uniform_401());
    };
    match (&route.cfg.auth, token) {
        (RouteAuth::Signed { verify, secret }, None) => {
            signed(sh, route, verify, secret, &parts.headers, body, source).await
        }
        (RouteAuth::Hint { .. }, Some(_)) => hint(sh, route, &parts.headers, &body, source).await,
        _ => {
            sh.secrets.decoy().await;
            dummy_work(&body);
            auth_fail(
                sh,
                Some(&route.cfg.connection),
                source,
                Cause::UnknownRoute,
                uniform_401(),
            )
        }
    }
}

fn topic_of(route: &RouteRt, headers: &HeaderMap) -> Option<Topic> {
    let mut it = headers.get_all(route.cfg.topic_header_name()).iter();
    match (it.next(), it.next()) {
        (None, _) if !route.cfg.topic_required => Topic::parse(DEFAULT_TOPIC).ok(),
        (Some(v), None) => v.to_str().ok().and_then(|s| Topic::parse(s.trim()).ok()),
        _ => None,
    }
}

fn kept_headers(route: &RouteRt, headers: &HeaderMap) -> Vec<(String, String)> {
    let mut names: Vec<String> = vec!["content-type".to_owned()];
    names.push(route.cfg.topic_header_name().to_owned());
    names.extend(route.cfg.keep_headers.iter().cloned());
    let mut out = Vec::new();
    for n in names {
        let mut it = headers.get_all(n.as_str()).iter();
        if let (Some(v), None) = (it.next(), it.next())
            && let Ok(s) = v.to_str()
            && s.len() <= 256
            && s.bytes().all(|b| (0x20..=0x7e).contains(&b))
        {
            out.push((n, s.to_owned()));
        }
    }
    out
}

async fn signed(
    sh: &Shared,
    route: &RouteRt,
    verify_cfg: &crate::verify::VerifyConfig,
    secret: &crate::SecretRef,
    headers: &HeaderMap,
    body: Bytes,
    source: Option<IpAddr>,
) -> Resp {
    let id = &route.cfg.connection;
    let fail = |cause: Cause| auth_fail(sh, Some(id), source, cause, uniform_401());

    // 8. Secret set from the cache (route existence came from configuration, HK-I12), then
    // the signature.
    let Ok(set) = sh.secrets.get(secret).await else {
        dummy_work(&body);
        return fail(Cause::NoSecret);
    };
    let Ok(view) = HeaderView::new(headers.iter().map(|(n, v)| (n.as_str(), v.as_bytes()))) else {
        dummy_work(&body);
        return fail(Cause::BadHeaders);
    };
    let wall = sh.wall_now();
    let verified = match verify(verify_cfg, &view, &body, &set, wall) {
        Ok(v) => v,
        Err(e) => {
            // A mismatch computed one MAC per secret value; every other refusal came before
            // any MAC. Top up to the cost of an unknown name.
            let computed = if matches!(e, crate::verify::VerifyError::Mismatch) {
                set.len()
            } else {
                0
            };
            drop(set);
            dummy_work_after(&body, computed);
            return fail(Cause::Verify(e));
        }
    };
    drop(set);
    // A verified delivery spends the route budget (HK-I13).
    if let Err(l) = lock(&sh.route_limiter).take(id.as_str(), sh.clock.monotonic()) {
        return limited(sh, Some(id), l);
    }

    // 9. Topic (only now), type of this route, dedupe key, durable accept.
    let Some(topic) = topic_of(route, headers) else {
        return fail(Cause::MissingTopic);
    };
    let ct_ok = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|s| route.cfg.content_types.contains(&media_type(s)));
    if !ct_ok {
        return deny(sh, Some(id), RejectClass::ContentType, reply(415, &[]));
    }
    let key = DedupeKey::for_delivery(id, &verified, &body);
    if verified.id_discarded() {
        tracing::warn!(target: "reyin_hooks::inbound", "delivery id header discarded; keyed by digest");
    }
    let skew = verified.timestamp().map(|t| match wall.duration_since(t) {
        Ok(d) => i64::try_from(d.as_secs()).unwrap_or(i64::MAX),
        Err(e) => -i64::try_from(e.duration().as_secs()).unwrap_or(i64::MAX),
    });
    let Some(delivery_id) = new_delivery_id() else {
        return deny(
            sh,
            Some(id),
            RejectClass::Unavailable,
            reply(503, &[retry_after(sh.retry_after)]),
        );
    };
    let digest: [u8; 32] = Sha256::digest(&body).into();
    let mut d = InboundDelivery::pending(
        delivery_id,
        id.clone(),
        topic,
        key.as_str().to_owned(),
        wall,
        Some(body),
        digest,
    );
    d.upstream_id = verified.delivery_id().map(str::to_owned);
    d.headers = kept_headers(route, headers);
    d.source = source;
    d.kind = DeliveryKind::Signed;
    {
        let mut st = lock(&sh.status);
        if let Some(c) = st.connections.get_mut(id) {
            c.last_verified = Some(wall);
            c.last_skew_secs = skew;
        }
    }
    store_accept(sh, id, d).await
}

async fn hint(
    sh: &Shared,
    route: &RouteRt,
    headers: &HeaderMap,
    body: &Bytes,
    source: Option<IpAddr>,
) -> Resp {
    // A hint (WH-18): the topic and the arrival time are all that is used; the body is
    // discarded after the size check and its digest kept (HK-S12). The reply does not depend
    // on the body or on any header. The token is a filter: it never keys dedupe.
    let id = &route.cfg.connection;
    let topic = topic_of(route, headers)
        .or_else(|| Topic::parse(DEFAULT_TOPIC).ok())
        .unwrap_or_else(|| unreachable!("the default topic is valid"));
    let Some(delivery_id) = new_delivery_id() else {
        return deny(
            sh,
            Some(id),
            RejectClass::Unavailable,
            reply(503, &[retry_after(sh.retry_after)]),
        );
    };
    let digest: [u8; 32] = Sha256::digest(body).into();
    let wall = sh.wall_now();
    // Each hint is its own delivery: collapsing is the fetch limiter's job (HK-E20), and a
    // repeated hint with the same body must not be swallowed for seven days.
    let key = format!("{id}:hint:{delivery_id}");
    let mut d = InboundDelivery::pending(delivery_id, id.clone(), topic, key, wall, None, digest);
    d.kind = DeliveryKind::Hint;
    d.source = source;
    d.headers = Vec::new();
    store_accept(sh, id, d).await
}

async fn store_accept(sh: &Shared, id: &ConnectionId, d: InboundDelivery) -> Resp {
    let ctx = AcceptContext {
        now: sh.wall_now(),
        dedupe_ttl: sh.retention.dedupe_ttl,
        max_pending: sh.limits.max_pending,
        max_pending_per_connection: sh.limits.max_pending_per_connection,
    };
    // The reply is decided only after the store answered (HK-I7). Once it said yes the row is
    // durable and nothing below can turn the answer into a 503.
    match sh.store.accept(d, ctx).await {
        Ok(a) => {
            let mut st = lock(&sh.status);
            if let Some(c) = st.connections.get_mut(id) {
                match a {
                    Accepted::New { .. } => c.accepted += 1,
                    Accepted::Duplicate { .. } => c.duplicate += 1,
                }
            }
            accepted_reply(a.delivery_id())
        }
        Err(e) => {
            tracing::warn!(target: "reyin_hooks::inbound", full = matches!(e, StoreError::Full), "delivery not stored");
            deny(
                sh,
                Some(id),
                RejectClass::Unavailable,
                reply(503, &[retry_after(sh.retry_after)]),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_grammar_table() {
        assert!(matches!(parse_path("/healthz"), Target::Health));
        assert!(matches!(
            parse_path("/hooks/shop"),
            Target::Hook {
                name: "shop",
                token: None
            }
        ));
        let tok = "a".repeat(22);
        let p = format!("/hooks/shop/{tok}");
        assert!(matches!(
            parse_path(&p),
            Target::Hook { token: Some(_), .. }
        ));
        for bad in [
            "/",
            "/hooks",
            "/hooks/",
            "/hooks//",
            "/hooks/Shop",
            "/hooks/a b",
            "/hooks/shop/",
            "/hooks/shop/short",
            "/hooks/shop/x/y",
            "/hooks/a%2fb",
            "/hooks/shop/..",
            "/healthz/",
            "/control",
            "/hooks/../x",
        ] {
            assert!(matches!(parse_path(bad), Target::Other), "{bad}");
        }
    }

    #[test]
    fn host_port_stripping() {
        assert_eq!(strip_port("example.com:443"), "example.com");
        assert_eq!(strip_port("example.com"), "example.com");
        assert_eq!(strip_port("[::1]:8633"), "[::1]");
        assert_eq!(strip_port("[::1]"), "[::1]");
    }
}
