// SPDX-FileCopyrightText: 2026 Fernando Sanjar Mazzilli
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The `http_request` flow step: the [`ActionExecutor`] over the guarded client.
//!
//! The one rule of this module is that **the destination is decided by the connection, never
//! by the step**. A step names a connection alias, a method, a path and (literal) headers; the
//! host, the port, the scheme and the credential all come from the [`Destination`] the host
//! built for that connection from its own configuration:
//!
//! * the host and port are fixed text of the [`Destination`]; a step has no member that could
//!   carry one, and the path and query a flow computed from a delivery are rebuilt by
//!   [`UrlBuilder`] as segments and pairs (HK-E18), so `../`, `%2e%2e`, `?`, `#` and `@` cannot
//!   leave the path or add a parameter; the final URL then passes the strict URL check, the
//!   connection's allow list and the address vetting of the client (HK-E1 to HK-E8);
//! * header **names** come from the flow file's keys (object keys are never interpolated, so
//!   no delivery chooses one) and must be on a fixed list (HK-E17 plus this module's list); the
//!   values are literal text the flow validator already refused to fill from data;
//! * the credential reaches the request only through the connection's auth slot, which the
//!   client attaches for the connection's own hosts (HK-E19); this module reads the secret only
//!   to remove an echo of it from the answer;
//! * redirects follow the connection's policy (off unless the host configured otherwise,
//!   HK-E8), the response is capped while it streams (HK-E10) and again here at what a step
//!   output may hold, and nothing is retried here: one attempt per call (HK-E13), the engine
//!   decides about a retry from the error class;
//! * a `POST` or `PATCH` always carries the step key as `Idempotency-Key` (HK-E14); `GET`,
//!   `PUT` and `DELETE` carry it only when the step says `idempotency_key: true`. A dry run
//!   builds and shows the request and sends nothing.
//!
//! Errors are fixed sentences: no URL, host, header value, body text or credential in them.
//!
//! Limits (stated, not hidden): the path of a request is a list of non-empty segments, so a
//! trailing slash is refused; the executor reports `idempotent: false` (the engine asks it
//! without the step's parameters), so a step that may be repeated after an unknown outcome
//! says `idempotent: true` itself, which the flow validator accepts for `GET`, `PUT`, `DELETE`
//! and `idempotency_key: true`; the response headers are not part of the output.

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

use bytes::Bytes;
use reyin_flow::{
    ActionDefaults, ActionError, ActionErrorCode, ActionExecutor, ActionOutput, BoxFuture,
    ParamIssue, SecretRef, StepContext,
};
use serde_json::{Map, Value, json};
use zeroize::Zeroizing;

use super::{
    AuthSlot, ConnectionEgress, GuardedClient, HttpError, IdempotencyKey, Method, NetKind, Request,
    Response,
};
use crate::config::ConfigError;
use crate::egress::{AllowEntry, PolicyViolation, UrlBuilder};
use crate::secrets::SecretSetStore;
use crate::types::ConnectionId;

/// The kind this executor handles.
pub const KIND: &str = "http_request";

/// The most bytes of response body a step output may hold (the engine's own cap for a kept
/// output is the same 256 KiB; the executor refuses before it builds the value).
pub const MAX_OUTPUT_BODY: usize = 256 * 1024;

/// The most `expect_status` entries.
const MAX_EXPECT_STATUS: usize = 8;

/// Where an elided secret was.
const SECRET: &str = "<secret>";

const MEMBERS: &[&str] = &[
    "connection",
    "method",
    "path",
    "query",
    "headers",
    "body",
    "expect_status",
    "idempotency_key",
];

/// Header names a step may set: a fixed list. `Accept` is the client's, `Content-Length` and
/// the framing headers are reserved (HK-E17), the credential headers and the idempotency header
/// belong to the connection and the step key, and no `x-` name is open: a header that tells a
/// server who the caller is or what the request "really" was cannot be added by a flow.
const ALLOWED_HEADERS: &[&str] = &[
    "accept-language",
    "cache-control",
    "content-language",
    "content-type",
    "if-match",
    "if-modified-since",
    "if-none-match",
    "if-unmodified-since",
    "prefer",
    "x-api-version",
    "x-correlation-id",
    "x-request-id",
];

/// Whether a step may set the header `name` (any case).
#[must_use]
pub fn header_name_allowed(name: &str) -> bool {
    ALLOWED_HEADERS.contains(&name.to_ascii_lowercase().as_str())
}

/// Whether `value` is plain visible ASCII text (what the client accepts for a header).
fn header_value_ok(value: &str) -> bool {
    value.is_ascii() && !value.bytes().any(|b| b.is_ascii_control())
}

// ---- destinations ----------------------------------------------------------------------------

/// What a connection lets a step reach: one host (and port), and the credential slot of the
/// connection. Built by the host from its configuration; a flow file cannot name or change it.
#[derive(Clone)]
pub struct Destination {
    id: ConnectionId,
    host: String,
    port: Option<u16>,
    /// The name of the query parameter the credential slot fills, so a step cannot send a
    /// second one of the same name.
    credential_query: Option<String>,
    /// The header the credential slot fills (lowercase), so a step cannot name it.
    auth_header: Option<String>,
    /// The user name of a Basic slot (the echo scrub knows the encoded form).
    basic_user: Option<String>,
    credential: Option<(SecretRef, Arc<dyn SecretSetStore>)>,
}

impl fmt::Debug for Destination {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The connection only: the host is configuration, the credential is not shown.
        f.debug_struct("Destination")
            .field("id", &self.id)
            .field("credential", &self.credential.is_some())
            .finish_non_exhaustive()
    }
}

impl Destination {
    /// The destination of `connection`: `host` (a lowercase DNS name, never an address) on
    /// `port` (`None` for 443). The credential slot and its store are taken from the
    /// connection's egress rules, so the executor and the client use the same ones. The host
    /// must also be on the connection's allow list, which the client enforces again.
    ///
    /// # Errors
    ///
    /// [`ConfigError::Invalid`] for a host that is not a plain DNS name or is not allowed by
    /// the connection.
    pub fn new(
        connection: &ConnectionEgress,
        host: &str,
        port: Option<u16>,
    ) -> Result<Self, ConfigError> {
        let named = AllowEntry::host(host)?;
        let plain = !host.contains(['*', ':', '[', ']'])
            && host.bytes().any(|b| b.is_ascii_alphabetic())
            && host.contains('.');
        if !plain
            || !connection.allow.contains(&match port {
                Some(p) => named.with_ports(&[p])?,
                None => named,
            })
        {
            return Err(ConfigError::Invalid("destination host"));
        }
        let (credential_query, auth_header, basic_user, credential) = match &connection.auth {
            None => (None, None, None, None),
            Some((slot, store)) => (
                match slot {
                    AuthSlot::Query { name, .. } => Some(name.to_ascii_lowercase()),
                    _ => None,
                },
                slot.header_name().map(|n| n.as_str().to_owned()),
                match slot {
                    AuthSlot::Basic { user, .. } => Some(user.clone()),
                    _ => None,
                },
                Some((slot.secret().clone(), Arc::clone(store))),
            ),
        };
        Ok(Self {
            id: connection.id.clone(),
            host: host.to_owned(),
            port,
            credential_query,
            auth_header,
            basic_user,
            credential,
        })
    }

    /// The connection.
    #[must_use]
    pub fn id(&self) -> &ConnectionId {
        &self.id
    }
}

// ---- the executor ----------------------------------------------------------------------------

/// The `http_request` executor.
pub struct HttpRequestExecutor {
    /// `None` when no connection has a destination: every step is then refused as unbound.
    client: Option<Arc<GuardedClient>>,
    destinations: HashMap<String, Destination>,
}

impl fmt::Debug for HttpRequestExecutor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpRequestExecutor")
            .field("destinations", &self.destinations.len())
            .finish_non_exhaustive()
    }
}

impl HttpRequestExecutor {
    /// An executor over `client` for the given destinations, keyed by connection name (the
    /// alias a stored flow uses).
    #[must_use]
    pub fn new(
        client: Option<Arc<GuardedClient>>,
        destinations: impl IntoIterator<Item = Destination>,
    ) -> Self {
        Self {
            client,
            destinations: destinations
                .into_iter()
                .map(|d| (d.id.as_str().to_owned(), d))
                .collect(),
        }
    }

    /// Whether a step may name this connection: it has a destination.
    #[must_use]
    pub fn is_bound(&self, connection: &str) -> bool {
        self.destinations.contains_key(connection)
    }

    /// Parse and build the request of one step. Pure: nothing is sent and no secret is read.
    fn build(&self, params: &Value, cx_key: &reyin_flow::IdemKey) -> Result<Built, ActionError> {
        let p = Parsed::from_value(params)?;
        let dest = self
            .destinations
            .get(p.connection)
            .ok_or_else(|| ActionError::permanent(ActionErrorCode::Policy, MSG_UNBOUND))?;
        // The address: the connection's host and port, the path as segments, the query as pairs.
        let mut url = UrlBuilder::new(&dest.host);
        if let Some(port) = dest.port {
            url = url.port(port);
        }
        if p.path != "/" {
            let Some(rest) = p.path.strip_prefix('/') else {
                return Err(invalid());
            };
            for segment in rest.split('/') {
                // An empty segment (a trailing slash) is refused by the builder.
                url = url.path_segment(&decode(segment).ok_or_else(invalid)?);
            }
        }
        for (k, v) in &p.query {
            // The key as the server will read it: compared after decoding, so `ke%79` is `key`.
            let key = decode(k).ok_or_else(invalid)?;
            if dest
                .credential_query
                .as_deref()
                .is_some_and(|q| q.eq_ignore_ascii_case(&key))
            {
                return Err(invalid());
            }
            url = url.query_pair(&key, &decode(v).ok_or_else(invalid)?);
        }
        let url = url
            .build()
            .map_err(|_| ActionError::permanent(ActionErrorCode::Policy, MSG_ADDRESS))?;
        let target = url.endpoint().path_and_query().to_owned();
        let mut request = Request::new(p.method.clone(), url).map_err(|_| invalid())?;
        let mut shown_headers = Map::new();
        let mut has_type = false;
        let mut seen = std::collections::BTreeSet::new();
        for (name, value) in &p.headers {
            let lower = name.to_ascii_lowercase();
            if !header_name_allowed(name) || dest.auth_header.as_deref() == Some(lower.as_str()) {
                return Err(ActionError::permanent(
                    ActionErrorCode::Policy,
                    "a header name is not allowed on a step",
                ));
            }
            // Names that differ only by case are one header: refused, so what is sent is what
            // the dry run shows.
            if !seen.insert(lower) {
                return Err(invalid());
            }
            has_type |= name.eq_ignore_ascii_case("content-type");
            request = request.header(name, value).map_err(|e| map_error(&e))?;
            shown_headers.insert(
                name.to_ascii_lowercase(),
                Value::String((*value).to_owned()),
            );
        }
        let mut body_text = None;
        if let Some(body) = p.body {
            let bytes = match body {
                Value::String(s) => {
                    if !has_type {
                        request = request
                            .header("content-type", "text/plain; charset=utf-8")
                            .map_err(|e| map_error(&e))?;
                        shown_headers.insert(
                            "content-type".to_owned(),
                            Value::String("text/plain; charset=utf-8".to_owned()),
                        );
                    }
                    Bytes::from(s.clone().into_bytes())
                }
                Value::Object(_) | Value::Array(_) => {
                    Bytes::from(serde_json::to_vec(body).map_err(|_| invalid())?)
                }
                _ => return Err(invalid()),
            };
            body_text = Some(body.clone());
            request = request.body(bytes).map_err(|e| map_error(&e))?;
        }
        let key = matches!(p.method, Method::POST | Method::PATCH) || p.idempotency_key;
        if key {
            request = request
                .idempotency_key(IdempotencyKey::from_idem(cx_key).map_err(|e| map_error(&e))?);
        }
        Ok(Built {
            method: p.method.clone(),
            request,
            dest: dest.id.clone(),
            expect: p.expect_status,
            shown: json!({
                "method": p.method.as_str(),
                "host": dest.host,
                "target": target,
                "headers": shown_headers,
                "body": body_text.unwrap_or(Value::Null),
                "idempotency_key": key,
            }),
        })
    }
}

const MSG_UNBOUND: &str = "the step's connection has no outbound host";
const MSG_ADDRESS: &str = "the request address is refused";

fn invalid() -> ActionError {
    ActionError::permanent(
        ActionErrorCode::Invalid,
        "the request parameters are not valid",
    )
}

/// The decoded text of one percent-encoded component: only `%XX` escapes and bytes that
/// need none. `None` for a stray `%`, a non-ASCII byte or a result that is not UTF-8.
pub(super) fn decode(text: &str) -> Option<String> {
    let b = text.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' => {
                let hex = |c: u8| char::from(c).to_digit(16);
                let hi = hex(*b.get(i + 1)?)?;
                let lo = hex(*b.get(i + 2)?)?;
                out.push(u8::try_from(hi * 16 + lo).ok()?);
                i += 3;
            }
            c if c.is_ascii() && !c.is_ascii_control() => {
                out.push(c);
                i += 1;
            }
            _ => return None,
        }
    }
    String::from_utf8(out).ok()
}

/// The step's parameters, after the engine resolved them.
struct Parsed<'a> {
    connection: &'a str,
    method: Method,
    path: &'a str,
    /// Keys and values as text: a number or a boolean is its text.
    query: Vec<(String, String)>,
    headers: Vec<(&'a str, &'a str)>,
    body: Option<&'a Value>,
    expect_status: Option<Vec<u16>>,
    idempotency_key: bool,
}

fn method_of(text: &str) -> Option<Method> {
    match text {
        "GET" => Some(Method::GET),
        "POST" => Some(Method::POST),
        "PUT" => Some(Method::PUT),
        "PATCH" => Some(Method::PATCH),
        "DELETE" => Some(Method::DELETE),
        _ => None,
    }
}

fn status_list(v: &Value) -> Option<Vec<u16>> {
    let items = v.as_array()?;
    if items.is_empty() || items.len() > MAX_EXPECT_STATUS {
        return None;
    }
    items
        .iter()
        .map(|i| {
            i.as_u64()
                .and_then(|n| u16::try_from(n).ok())
                .filter(|n| (100..=599).contains(n))
        })
        .collect()
}

impl<'a> Parsed<'a> {
    fn from_value(params: &'a Value) -> Result<Self, ActionError> {
        let m = params.as_object().ok_or_else(invalid)?;
        if m.keys().any(|k| !MEMBERS.contains(&k.as_str())) {
            return Err(invalid());
        }
        let text = |k: &str| m.get(k).and_then(Value::as_str).ok_or_else(invalid);
        let headers = || -> Result<Vec<(&'a str, &'a str)>, ActionError> {
            match m.get("headers") {
                None => Ok(Vec::new()),
                Some(Value::Object(o)) => o
                    .iter()
                    .map(|(n, v)| v.as_str().map(|s| (n.as_str(), s)).ok_or_else(invalid))
                    .collect(),
                Some(_) => Err(invalid()),
            }
        };
        let query = || -> Result<Vec<(String, String)>, ActionError> {
            match m.get("query") {
                None => Ok(Vec::new()),
                Some(Value::Object(o)) => o
                    .iter()
                    .map(|(n, v)| match v {
                        Value::String(s) => Ok((n.clone(), s.clone())),
                        Value::Number(x) => Ok((n.clone(), x.to_string())),
                        Value::Bool(b) => Ok((n.clone(), b.to_string())),
                        _ => Err(invalid()),
                    })
                    .collect(),
                Some(_) => Err(invalid()),
            }
        };
        let method = method_of(text("method")?).ok_or_else(invalid)?;
        let body = m.get("body");
        if body.is_some() && matches!(method, Method::GET) {
            return Err(invalid());
        }
        Ok(Self {
            connection: text("connection")?,
            method,
            path: text("path")?,
            query: query()?,
            headers: headers()?,
            body,
            expect_status: match m.get("expect_status") {
                None => None,
                Some(v) => Some(status_list(v).ok_or_else(invalid)?),
            },
            idempotency_key: match m.get("idempotency_key") {
                None => false,
                Some(Value::Bool(b)) => *b,
                Some(_) => return Err(invalid()),
            },
        })
    }
}

/// One built request and what a dry run shows of it.
struct Built {
    method: Method,
    request: Request,
    dest: ConnectionId,
    expect: Option<Vec<u16>>,
    shown: Value,
}

// ---- errors and answers ------------------------------------------------------------------------

pub(super) fn map_error(e: &HttpError) -> ActionError {
    use ActionErrorCode as C;
    match e {
        HttpError::Policy(_) => {
            ActionError::permanent(C::Policy, "the egress policy refused the request")
        }
        HttpError::Network(NetKind::RateLimited) => {
            ActionError::transient(C::RateLimited, "the local request rate limit is reached")
        }
        HttpError::Network(NetKind::Protocol) => {
            ActionError::permanent(C::Network, "the service did not answer as HTTP/1.1")
        }
        // Nothing was written to the network: said so, so a person reading a stopped run knows
        // the service never saw the request.
        HttpError::Network(NetKind::Dns | NetKind::Connect) => {
            ActionError::transient(C::Network, "no connection could be made: nothing was sent")
        }
        HttpError::Network(_) => ActionError::transient(C::Network, "the network call failed"),
        HttpError::Timeout => ActionError::transient(C::Timeout, "the request timed out"),
        HttpError::ResponseTooLarge => {
            ActionError::permanent(C::Policy, "the response is larger than the cap")
        }
        HttpError::Tls => {
            ActionError::permanent(C::Network, "the TLS handshake or certificate check failed")
        }
        HttpError::Build(_) => ActionError::permanent(C::Invalid, "the request could not be built"),
        HttpError::Upstream { .. } => {
            ActionError::permanent(C::Upstream, "the service answered with a failing status")
        }
    }
}

/// The service received the request and answered, but the answer cannot be used (a redirect
/// that is not followed, a type or size that is refused, bytes that are not what they say).
/// For `GET` nothing can have changed there, so it is a plain failure. For any other method
/// the request may have taken effect: the error is retryable `Upstream`, which the engine
/// treats as an unknown outcome, so a step that is not idempotent stops `Interrupted` for a
/// person instead of failing "as refused" and being run again.
fn answer_refused(method: &Method) -> ActionError {
    use ActionErrorCode as C;
    if *method == Method::GET {
        ActionError::permanent(C::Upstream, "the answer of the service cannot be used")
    } else {
        ActionError::transient(
            C::Upstream,
            "the service answered, but the answer cannot be used: the request may have taken effect",
        )
    }
}

/// The error of a failed call: a failure after the request was sent and the answer came back
/// is [`answer_refused`]; everything else is [`map_error`].
pub(super) fn send_error(e: &HttpError, method: &Method) -> ActionError {
    match e {
        HttpError::Policy(
            PolicyViolation::RedirectNotAllowed
            | PolicyViolation::TooManyRedirects
            | PolicyViolation::ContentTypeNotAllowed,
        )
        | HttpError::ResponseTooLarge
        | HttpError::Network(NetKind::Protocol) => answer_refused(method),
        _ => map_error(e),
    }
}

/// The error for a status the step did not expect.
pub(super) fn status_error(r: &Response) -> ActionError {
    use ActionErrorCode as C;
    let mut e = match r.status.as_u16() {
        401 | 403 => ActionError::permanent(C::Unauthorized, "the service refused the credential"),
        404 => ActionError::permanent(C::NotFound, "the service has no such thing"),
        429 => ActionError::transient(C::RateLimited, "the service asked to slow down"),
        408 | 425 | 500 | 502 | 503 | 504 => {
            ActionError::transient(C::Upstream, "the service failed or is busy")
        }
        _ => ActionError::permanent(
            C::Upstream,
            "the service answered with an unexpected status",
        ),
    };
    if e.retryable {
        e.retry_after = r.retry_after;
    }
    e
}

/// What the echo scrub removes: the credential and the forms a service or a client may give
/// back (see [`forms`]).
pub(super) type Needles = Vec<Zeroizing<String>>;

/// Removes every exact occurrence of a needle from the strings and the keys of `value`.
pub(super) fn scrub(value: &mut Value, needles: &[Zeroizing<String>]) {
    let clean = |s: &str| -> Option<String> {
        let mut out: Option<String> = None;
        for n in needles {
            let hay = out.as_deref().unwrap_or(s);
            if hay.contains(n.as_str()) {
                out = Some(hay.replace(n.as_str(), SECRET));
            }
        }
        out
    };
    match value {
        Value::String(s) => {
            if let Some(t) = clean(s) {
                *s = t;
            }
        }
        Value::Array(a) => a.iter_mut().for_each(|v| scrub(v, needles)),
        Value::Object(m) => {
            let old = std::mem::take(m);
            for (k, mut v) in old {
                scrub(&mut v, needles);
                m.insert(clean(&k).unwrap_or(k), v);
            }
        }
        _ => {}
    }
}

/// The forms of a credential worth removing from an answer: the text itself, its JSON-escaped
/// and percent-encoded forms, and for a Basic slot the base64 of `user:secret` (padded and
/// not) and the whole `Basic` value. Derived forms under 8 bytes are left out (too short to
/// tell from other text).
pub(super) fn forms(secret: &str, basic_user: Option<&str>) -> Needles {
    use base64::Engine as _;
    // Every intermediate is a `Zeroizing` string: a copy of the credential is wiped when freed.
    let z = |t: String| Zeroizing::new(t);
    let mut out: Vec<Zeroizing<String>> = vec![z(secret.to_owned())];
    let mut derived: Vec<Zeroizing<String>> = Vec::new();
    if let Ok(j) = serde_json::to_string(secret) {
        derived.push(z(j.trim_matches('"').to_owned()));
    }
    derived.push(z(crate::egress::percent_encode(secret)));
    if let Some(user) = basic_user {
        let raw = z(format!("{user}:{secret}"));
        let std = z(base64::engine::general_purpose::STANDARD.encode(raw.as_bytes()));
        derived.push(z(format!("Basic {}", *std)));
        derived.push(z(std.trim_end_matches('=').to_owned()));
        derived.push(std);
    }
    out.extend(derived.into_iter().filter(|d| d.len() >= 8));
    out.sort_by(|a, b| a.as_str().cmp(b.as_str()));
    out.dedup_by(|a, b| a.as_str() == b.as_str());
    // Longest first, so a whole `Basic <b64>` goes before the base64 inside it.
    out.sort_by_key(|n| std::cmp::Reverse(n.len()));
    out
}

fn body_value(
    r: &Response,
    method: &Method,
    needles: &[Zeroizing<String>],
) -> Result<Value, ActionError> {
    if r.body.is_empty() {
        return Ok(Value::Null);
    }
    if r.body.len() > MAX_OUTPUT_BODY {
        return Err(answer_refused(method));
    }
    let media = r
        .headers
        .get(http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|v| {
            v.split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase()
        })
        .unwrap_or_default();
    let mut value = if media == "application/json" || media.ends_with("+json") {
        serde_json::from_slice(&r.body).map_err(|_| answer_refused(method))?
    } else {
        Value::String(String::from_utf8(r.body.to_vec()).map_err(|_| answer_refused(method))?)
    };
    scrub(&mut value, needles);
    Ok(value)
}

impl HttpRequestExecutor {
    /// The values of the connection's credential, to remove an echo of it from the answer.
    async fn needles(&self, id: &ConnectionId) -> Result<Needles, ActionError> {
        let Some(dest) = self.destinations.get(id.as_str()) else {
            return Ok(Vec::new());
        };
        let Some((secret, store)) = dest.credential.as_ref() else {
            return Ok(Vec::new());
        };
        // Nothing has been sent yet: a credential that cannot be read is a definite failure.
        let set = store.get_set(secret).await.map_err(|_| {
            ActionError::permanent(ActionErrorCode::Internal, "the credential is not available")
        })?;
        Ok(set
            .iter()
            .filter_map(|v| std::str::from_utf8(v.expose()).ok())
            .flat_map(|s| forms(s, dest.basic_user.as_deref()))
            .collect())
    }

    async fn run(&self, cx: &StepContext, params: Value) -> Result<ActionOutput, ActionError> {
        let built = self.build(&params, &cx.key)?;
        let client = self
            .client
            .as_ref()
            .ok_or_else(|| ActionError::permanent(ActionErrorCode::Policy, MSG_UNBOUND))?;
        let needles = self.needles(&built.dest).await?;
        let response = client
            .send(built.request, &built.dest)
            .await
            .map_err(|e| send_error(&e, &built.method))?;
        let status = response.status.as_u16();
        let expected = match &built.expect {
            Some(list) => list.contains(&status),
            None => response.status.is_success(),
        };
        if !expected {
            return Err(status_error(&response));
        }
        let body = body_value(&response, &built.method, &needles)?;
        Ok(ActionOutput::new(json!({"status": status, "body": body})))
    }
}

impl ActionExecutor for HttpRequestExecutor {
    fn kind(&self) -> &'static str {
        KIND
    }

    fn validate(&self, params: &Value) -> Vec<ParamIssue> {
        validate_params(params, |c| {
            self.destinations.get(c).map(|d| Slot {
                query: d.credential_query.as_deref(),
                header: d.auth_header.as_deref(),
            })
        })
    }

    fn execute<'a>(
        &'a self,
        cx: &'a StepContext,
        params: Value,
    ) -> BoxFuture<'a, Result<ActionOutput, ActionError>> {
        Box::pin(self.run(cx, params))
    }

    fn dry_run<'a>(
        &'a self,
        cx: &'a StepContext,
        params: Value,
    ) -> BoxFuture<'a, Result<ActionOutput, ActionError>> {
        Box::pin(async move {
            // The same parsing and building as a live call, up to the point of sending; no
            // secret is read and the client is never touched.
            let built = self.build(&params, &cx.key)?;
            Ok(ActionOutput::new(
                json!({"dry_run": true, "request": built.shown}),
            ))
        })
    }

    fn defaults(&self) -> ActionDefaults {
        // Five attempts, 30 s each, not idempotent (the engine asks without the parameters).
        let mut d = ActionDefaults::default();
        d.max_attempts = 5;
        d
    }
}

/// What a connection tells `validate` about its credential slot: the query parameter and the
/// header the slot fills (lowercase), which a step may not name.
struct Slot<'a> {
    query: Option<&'a str>,
    header: Option<&'a str>,
}

/// Whether a literal path can be sent: it starts with `/`, has no scheme, no empty segment and
/// no trailing slash. A path with a placeholder is checked on its literal text only (the
/// segments of a value are checked when the step runs).
fn path_shape_ok(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    path.starts_with('/')
        && !path.contains("://")
        && !path.contains("//")
        && !path.contains("..")
        && !path.contains('\\')
        && !path.split('/').any(|s| s == ".")
        && !["%2e", "%2f", "%5c", "%00"]
            .iter()
            .any(|e| lower.contains(e))
        && (path == "/" || !path.ends_with('/'))
        && (path.contains("{{") || path.split('/').skip(1).all(|s| decode(s).is_some()))
}

/// The findings on a step's parameters as the file has them (placeholders not yet resolved):
/// shape, members, method, the literal path, header names and values, a body on `GET`, a
/// template in a body that is not text and a connection that has no destination. `lookup`
/// answers for a connection name: `None` when it has no destination, else its credential
/// slot. Codes are stable `param_*` strings; no finding holds a value.
fn validate_params<'a>(
    params: &Value,
    lookup: impl Fn(&str) -> Option<Slot<'a>>,
) -> Vec<ParamIssue> {
    let mut out = Vec::new();
    let Some(m) = params.as_object() else {
        return vec![ParamIssue::new("param_wrong_type", "")];
    };
    let at = |k: &str| format!("/{}", k.replace('~', "~0").replace('/', "~1"));
    for k in m.keys().filter(|k| !MEMBERS.contains(&k.as_str())) {
        out.push(ParamIssue::new("param_unknown_member", &at(k)));
    }
    for k in ["connection", "method", "path"] {
        if !m.contains_key(k) {
            out.push(ParamIssue::new("param_missing", &at(k)));
        }
    }
    let mut slot = Slot {
        query: None,
        header: None,
    };
    match m.get("connection") {
        None => {}
        Some(Value::String(c)) => match lookup(c) {
            None => out.push(ParamIssue::new("param_connection_not_bound", "/connection")),
            Some(s) => slot = s,
        },
        Some(_) => out.push(ParamIssue::new("param_wrong_type", "/connection")),
    }
    let method = match m.get("method") {
        None => None,
        Some(Value::String(s)) => {
            let m = method_of(s);
            if m.is_none() {
                out.push(ParamIssue::new("param_bad_value", "/method"));
            }
            m
        }
        Some(_) => {
            out.push(ParamIssue::new("param_wrong_type", "/method"));
            None
        }
    };
    match m.get("path") {
        None => {}
        Some(Value::String(p)) => {
            if !path_shape_ok(p) {
                out.push(ParamIssue::new("param_path_invalid", "/path"));
            }
        }
        Some(_) => out.push(ParamIssue::new("param_wrong_type", "/path")),
    }
    if let Some(v) = m.get("query") {
        match v {
            Value::Object(q) => {
                for (k, x) in q {
                    if !matches!(x, Value::String(_) | Value::Number(_) | Value::Bool(_)) {
                        out.push(ParamIssue::new(
                            "param_wrong_type",
                            &format!("/query{}", at(k)),
                        ));
                    }
                    // The key as the server will read it: after decoding.
                    let key = decode(k).unwrap_or_else(|| k.clone());
                    if slot
                        .query
                        .is_some_and(|c| c.eq_ignore_ascii_case(k) || c.eq_ignore_ascii_case(&key))
                    {
                        out.push(ParamIssue::new(
                            "param_credential_name",
                            &format!("/query{}", at(k)),
                        ));
                    }
                }
            }
            _ => out.push(ParamIssue::new("param_wrong_type", "/query")),
        }
    }
    let mut content_type = None;
    if let Some(v) = m.get("headers") {
        match v {
            Value::Object(h) => {
                let mut seen = std::collections::BTreeSet::new();
                for (k, x) in h {
                    let lower = k.to_ascii_lowercase();
                    let here = format!("/headers{}", at(k));
                    if !header_name_allowed(k) {
                        out.push(ParamIssue::new("param_header_not_allowed", &here));
                    } else if slot.header == Some(lower.as_str()) {
                        out.push(ParamIssue::new("param_auth_header", &here));
                    }
                    if !seen.insert(lower.clone()) {
                        out.push(ParamIssue::new("param_duplicate_header", &here));
                    }
                    match x.as_str() {
                        None => out.push(ParamIssue::new("param_wrong_type", &here)),
                        Some(t) => {
                            if !header_value_ok(t) {
                                out.push(ParamIssue::new("param_header_value", &here));
                            }
                            if lower == "content-type" {
                                content_type = Some(t.to_ascii_lowercase());
                            }
                        }
                    }
                }
            }
            _ => out.push(ParamIssue::new("param_wrong_type", "/headers")),
        }
    }
    if let Some(b) = m.get("body") {
        if !matches!(b, Value::String(_) | Value::Object(_) | Value::Array(_)) {
            out.push(ParamIssue::new("param_wrong_type", "/body"));
        } else if method == Some(Method::GET) {
            out.push(ParamIssue::new("param_body_on_get", "/body"));
        }
        // A string body is text with values written into it as they are: that is safe only for
        // plain text. For JSON, a form or XML a value could add members or fields: use an
        // object or an array body, which is encoded as a whole.
        if b.as_str().is_some_and(|t| t.contains("{{"))
            && content_type.as_deref().is_some_and(|c| {
                // Exactly `text/plain` (parameters allowed): `text/xml`, `text/json`, `text/html`
                // and the like are structured text a value could add elements or fields to.
                c.split(';').next().unwrap_or("").trim() != "text/plain"
            })
        {
            out.push(ParamIssue::new("param_body_template_unsafe", "/body"));
        }
    }
    if m.get("expect_status")
        .is_some_and(|v| status_list(v).is_none())
    {
        out.push(ParamIssue::new("param_bad_value", "/expect_status"));
    }
    if m.get("idempotency_key").is_some_and(|v| !v.is_boolean()) {
        out.push(ParamIssue::new("param_wrong_type", "/idempotency_key"));
    }
    out
}
