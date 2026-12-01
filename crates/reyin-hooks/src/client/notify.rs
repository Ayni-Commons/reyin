// SPDX-FileCopyrightText: 2026 Fernando Sanjar Mazzilli
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The `notify` flow step: the [`ActionExecutor`] for a short message to a person.
//!
//! Two destinations, both chosen by the host and never by the step:
//!
//! * `local` raises a notice on this machine and sends nothing: the host's [`LocalNotices`] sink
//!   records it (an audit row with the level and the ids of the run, a status counter). The
//!   text is **not** stored or logged: it may hold personal data copied from a delivery, and
//!   only a connection's `export_fields` may carry that out of the machine (FL-66).
//! * a **notify-webhook connection** (a [`NotifyTarget`]) POSTs the fixed JSON
//!   `{"level": ..., "message": ...}` to the one `https` URL the owner wrote in the
//!   configuration, through the guarded client (the same egress rules as `http_request`: only
//!   that host, no redirect, no private address, the response capped and discarded). The URL is
//!   configuration and is often a credential in itself (a chat webhook carries its token in the
//!   path), so its path and query are never shown by `Debug`, an error, a dry run or a status
//!   (a dry run shows no host either), and an echo of it in the message is removed.
//!
//! The message is scrubbed first (every configured secret and the URL's path, in the forms the
//! `http_request` scrub knows), then every control character, newline and bidirectional
//! control is replaced by a space (a value from a delivery cannot add a line or hide text), and
//! last it is cut to [`MAX_MESSAGE_BYTES`] bytes of UTF-8 on a character boundary, so a cut can
//! never leave half of a secret in the text. A cut is not silent: the step output then holds
//! `"truncated": true`. Errors are fixed
//! sentences. The kind is **not** idempotent: three attempts of 15 s, and after a request may
//! have been received the engine treats the outcome as unknown, exactly as for a `POST` of
//! `http_request`. Every `POST` carries the step key as `Idempotency-Key` (HK-E14).
//!
//! Limits (stated, not hidden): the body is the fixed pair `level` and `message` (a service that
//! wants other member names needs an adapter in front of it); the configured URL has no query
//! and no credentials in the authority; there is no desktop channel; chat markup in a message
//! (`<!channel>`, `@everyone`, links) is passed through as text, so `export_fields` should list
//! only fields the owner trusts and the template should be written with that in mind.

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use reyin_flow::{
    ActionDefaults, ActionError, ActionErrorCode, ActionExecutor, ActionOutput, BoxFuture,
    ParamIssue, SecretRef, StepContext,
};
use serde_json::{Value, json};

use super::executor::{Needles, decode, forms, map_error, scrub, send_error, status_error};
use super::{ConnectionEgress, GuardedClient, IdempotencyKey, Method, RedirectPolicy, Request};
use crate::config::ConfigError;
use crate::egress::{AllowEntry, UrlBuilder};
use crate::secrets::{SecretSetStore, SecretStoreError};
use crate::types::ConnectionId;

/// The kind this executor handles.
pub const KIND: &str = "notify";

/// The connection name of a notice on this machine.
pub const LOCAL: &str = "local";

/// The longest message that is sent or recorded, in bytes (1 KiB).
pub const MAX_MESSAGE_BYTES: usize = 1024;

/// Attempts per step.
pub const ATTEMPTS: u8 = 3;

/// The time of one attempt, in milliseconds.
pub const ATTEMPT_TIMEOUT_MS: u32 = 15_000;

/// The longest path of a configured URL, in bytes.
const MAX_PATH_BYTES: usize = 512;

const MEMBERS: &[&str] = &["connection", "message", "level"];

const MSG_UNBOUND: &str = "the step's connection is not a notify destination of this daemon";

/// What a notice says about itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    /// Information.
    Info,
    /// A warning.
    Warn,
    /// A failure someone should look at.
    Error,
}

impl Level {
    /// The text of a flow file: `info`, `warn` or `error`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Warn => "warn",
            Self::Error => "error",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        match text {
            "info" => Some(Self::Info),
            "warn" => Some(Self::Warn),
            "error" => Some(Self::Error),
            _ => None,
        }
    }
}

/// Where a `local` notice goes: the host records it. The sink is told the level and the length
/// of the message, never the text.
pub trait LocalNotices: Send + Sync {
    /// Records one notice of a live run.
    ///
    /// # Errors
    ///
    /// A fixed-sentence [`ActionError`] when it could not be recorded (the engine may retry).
    fn raise<'a>(
        &'a self,
        cx: &'a StepContext,
        level: Level,
        message_len: usize,
    ) -> BoxFuture<'a, Result<(), ActionError>>;
}

// ---- targets ---------------------------------------------------------------------------------

/// A notify-webhook connection: the one URL a `notify` step may POST to. Built by the host from
/// its configuration; a flow file cannot name or change it.
#[derive(Clone)]
pub struct NotifyTarget {
    id: ConnectionId,
    host: String,
    port: Option<u16>,
    path: Vec<String>,
}

impl fmt::Debug for NotifyTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The connection only: the URL is a credential in practice.
        f.debug_struct("NotifyTarget")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

impl NotifyTarget {
    /// The target of `connection` at `url`: `https`, a lowercase DNS name (never an address),
    /// an optional port, a path of plain segments, no query, no fragment, no credentials.
    /// `port` replaces the URL's port (test seam; `None` keeps the URL's).
    ///
    /// # Errors
    ///
    /// [`ConfigError::Invalid`] naming the kind of value that is wrong, never the value.
    pub fn parse(
        connection: ConnectionId,
        url: &str,
        port: Option<u16>,
    ) -> Result<Self, ConfigError> {
        let bad = |what: &'static str| ConfigError::Invalid(what);
        let u = url::Url::parse(url).map_err(|_| bad("notify url"))?;
        if u.scheme() != "https"
            || !u.username().is_empty()
            || u.password().is_some()
            || u.query().is_some()
            || u.fragment().is_some()
        {
            return Err(bad("notify url"));
        }
        let host = match u.host() {
            Some(url::Host::Domain(d)) => d.to_owned(),
            _ => return Err(bad("notify url host")),
        };
        let plain = host.len() <= 253
            && host == host.to_ascii_lowercase()
            && host.contains('.')
            && host.bytes().any(|b| b.is_ascii_alphabetic())
            && !host.contains(['*', ':', '[', ']']);
        if !plain || AllowEntry::host(&host).is_err() {
            return Err(bad("notify url host"));
        }
        if u.path().len() > MAX_PATH_BYTES {
            return Err(bad("notify url path"));
        }
        let mut path = Vec::new();
        if u.path() != "/" {
            for segment in u.path().trim_start_matches('/').split('/') {
                let text = decode(segment).ok_or_else(|| bad("notify url path"))?;
                if text.is_empty() || text == "." || text == ".." || text.contains(['/', '\\']) {
                    return Err(bad("notify url path"));
                }
                path.push(text);
            }
        }
        Ok(Self {
            id: connection,
            host,
            port: port.or_else(|| u.port()),
            path,
        })
    }

    /// The connection.
    #[must_use]
    pub fn id(&self) -> &ConnectionId {
        &self.id
    }

    /// The egress rules of this connection for the client: its host (and port) and nothing
    /// else, no private-address exception, no credential slot, no redirect.
    ///
    /// # Errors
    ///
    /// [`ConfigError::Invalid`] if the host or the port cannot be an allow entry.
    pub fn egress(&self) -> Result<ConnectionEgress, ConfigError> {
        let mut entry = AllowEntry::host(&self.host)?;
        if let Some(p) = self.port {
            entry = entry.with_ports(&[p])?;
        }
        let mut c = ConnectionEgress::new(self.id.clone());
        c.allow = vec![entry];
        c.redirects = RedirectPolicy::Off;
        Ok(c)
    }

    /// The pieces of the URL worth removing from a message: each segment long enough to be a
    /// token, and the path as a whole.
    fn needles(&self) -> Needles {
        let mut out: Needles = Vec::new();
        let whole = self.path.join("/");
        for text in self.path.iter().chain(std::iter::once(&whole)) {
            if text.len() >= 8 {
                out.extend(forms(text, None));
            }
        }
        out
    }
}

// ---- the executor ----------------------------------------------------------------------------

/// The `notify` executor.
pub struct NotifyExecutor {
    /// `None` when no connection has a target: every webhook step is then refused as unbound.
    client: Option<Arc<GuardedClient>>,
    targets: HashMap<String, NotifyTarget>,
    local: Option<Arc<dyn LocalNotices>>,
    /// Every secret of the host's configuration: none may leave in a message.
    secrets: Vec<(SecretRef, Arc<dyn SecretSetStore>)>,
}

impl fmt::Debug for NotifyExecutor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NotifyExecutor")
            .field("targets", &self.targets.len())
            .field("local", &self.local.is_some())
            .finish_non_exhaustive()
    }
}

impl NotifyExecutor {
    /// An executor over `client` for the given targets (keyed by connection name, the alias a
    /// stored flow uses), the `local` sink and the secrets to keep out of a message.
    #[must_use]
    pub fn new(
        client: Option<Arc<GuardedClient>>,
        targets: impl IntoIterator<Item = NotifyTarget>,
        local: Option<Arc<dyn LocalNotices>>,
        secrets: Vec<(SecretRef, Arc<dyn SecretSetStore>)>,
    ) -> Self {
        Self {
            client,
            targets: targets
                .into_iter()
                .map(|t| (t.id.as_str().to_owned(), t))
                .collect(),
            local,
            secrets,
        }
    }

    /// Whether a step may name this connection: `local` (when a sink is set) or a target.
    #[must_use]
    pub fn is_bound(&self, connection: &str) -> bool {
        if connection == LOCAL {
            self.local.is_some()
        } else {
            self.targets.contains_key(connection)
        }
    }
}

fn invalid() -> ActionError {
    ActionError::permanent(
        ActionErrorCode::Invalid,
        "the notify parameters are not valid",
    )
}

/// The step's parameters, after the engine resolved them.
struct Parsed<'a> {
    connection: &'a str,
    message: &'a str,
    level: Level,
}

impl<'a> Parsed<'a> {
    fn from_value(params: &'a Value) -> Result<Self, ActionError> {
        let m = params.as_object().ok_or_else(invalid)?;
        if m.keys().any(|k| !MEMBERS.contains(&k.as_str())) {
            return Err(invalid());
        }
        let text = |k: &str| m.get(k).and_then(Value::as_str).ok_or_else(invalid);
        let level = match m.get("level") {
            None => Level::Info,
            Some(v) => v.as_str().and_then(Level::parse).ok_or_else(invalid)?,
        };
        Ok(Self {
            connection: text("connection")?,
            message: text("message")?,
            level,
        })
    }
}

/// `text` cut to at most [`MAX_MESSAGE_BYTES`], on a character boundary.
fn capped(text: &str) -> (&str, bool) {
    if text.len() <= MAX_MESSAGE_BYTES {
        return (text, false);
    }
    let mut end = MAX_MESSAGE_BYTES;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    (&text[..end], true)
}

/// `text` with every control character, line or paragraph separator and bidirectional control
/// replaced by a space.
fn plain(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_control()
                || matches!(
                    c,
                    '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
                )
            {
                ' '
            } else {
                c
            }
        })
        .collect()
}

/// The step output: `delivered`, and `truncated` only when the message was cut.
fn delivered(truncated: bool) -> ActionOutput {
    ActionOutput::new(if truncated {
        json!({"delivered": true, "truncated": true})
    } else {
        json!({"delivered": true})
    })
}

impl NotifyExecutor {
    /// Every secret value of the configuration and the target's URL, in the forms a message
    /// could carry them. Nothing has been sent yet: a secret that cannot be read is a definite
    /// failure.
    async fn needles(&self, target: &NotifyTarget) -> Result<Needles, ActionError> {
        let mut out = target.needles();
        for (name, store) in &self.secrets {
            let set = match store.get_set(name).await {
                // A secret that is not there cannot be echoed.
                Err(SecretStoreError::NotFound) => continue,
                Ok(set) => set,
                Err(_) => {
                    return Err(ActionError::permanent(
                        ActionErrorCode::Internal,
                        "a configured secret is not available",
                    ));
                }
            };
            out.extend(
                set.iter()
                    .filter_map(|v| std::str::from_utf8(v.expose()).ok())
                    .flat_map(|s| forms(s, None)),
            );
        }
        Ok(out)
    }

    /// The request of one webhook step. Pure: nothing is sent and no secret is read; the
    /// message is already scrubbed and capped.
    fn request(
        target: &NotifyTarget,
        level: Level,
        message: &str,
        cx: &StepContext,
    ) -> Result<Request, ActionError> {
        let mut url = UrlBuilder::new(&target.host);
        if let Some(port) = target.port {
            url = url.port(port);
        }
        for segment in &target.path {
            url = url.path_segment(segment);
        }
        let url = url.build().map_err(|_| {
            ActionError::permanent(ActionErrorCode::Policy, "the notify address is refused")
        })?;
        let body = serde_json::to_vec(&json!({"level": level.as_str(), "message": message}))
            .map_err(|_| invalid())?;
        Request::new(Method::POST, url)
            .and_then(|r| r.header("content-type", "application/json"))
            .and_then(|r| r.body(Bytes::from(body)))
            .and_then(|r| IdempotencyKey::from_idem(&cx.key).map(|k| r.idempotency_key(k)))
            // The engine's attempt is 15 s: the client gives up first and says why.
            .map(|r| {
                r.timeout(Duration::from_millis(u64::from(ATTEMPT_TIMEOUT_MS) - 1000))
                    .accept_content_types(&[
                        "application/json",
                        "application/problem+json",
                        "text/plain",
                        "text/html",
                    ])
            })
            .map_err(|e| map_error(&e))
    }

    async fn run(&self, cx: &StepContext, params: Value) -> Result<ActionOutput, ActionError> {
        let p = Parsed::from_value(&params)?;
        if p.connection == LOCAL {
            let sink = self
                .local
                .as_ref()
                .ok_or_else(|| ActionError::permanent(ActionErrorCode::Policy, MSG_UNBOUND))?;
            // The text goes nowhere: only its (capped) length is recorded.
            let text = plain(p.message);
            let (text, cut) = capped(&text);
            sink.raise(cx, p.level, text.len()).await?;
            return Ok(delivered(cut));
        }
        let target = self
            .targets
            .get(p.connection)
            .ok_or_else(|| ActionError::permanent(ActionErrorCode::Policy, MSG_UNBOUND))?;
        let client = self
            .client
            .as_ref()
            .ok_or_else(|| ActionError::permanent(ActionErrorCode::Policy, MSG_UNBOUND))?;
        // Scrub, then neutralise, then cap: a cut can never leave half of a secret in the text.
        let needles = self.needles(target).await?;
        let mut text = Value::String(p.message.to_owned());
        scrub(&mut text, &needles);
        let text = plain(text.as_str().unwrap_or_default());
        let (text, cut) = capped(&text);
        let request = Self::request(target, p.level, text, cx)?;
        let response = client
            .send(request, &target.id)
            .await
            .map_err(|e| send_error(&e, &Method::POST))?;
        if !response.status.is_success() {
            return Err(status_error(&response));
        }
        // The answer is discarded: only that it was a success matters.
        Ok(delivered(cut))
    }
}

impl ActionExecutor for NotifyExecutor {
    fn kind(&self) -> &'static str {
        KIND
    }

    fn validate(&self, params: &Value) -> Vec<ParamIssue> {
        validate_params(params, |c| self.is_bound(c))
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
            // The same parsing as a live call, up to the point of acting: nothing is recorded,
            // nothing is sent, no secret is read (so the text itself is not shown).
            let p = Parsed::from_value(&params)?;
            let shown = if p.connection == LOCAL {
                if self.local.is_none() {
                    return Err(ActionError::permanent(ActionErrorCode::Policy, MSG_UNBOUND));
                }
                json!({"connection": LOCAL, "level": p.level.as_str()})
            } else {
                let target = self
                    .targets
                    .get(p.connection)
                    .ok_or_else(|| ActionError::permanent(ActionErrorCode::Policy, MSG_UNBOUND))?;
                // Build the request as a live call would, to catch what would be refused.
                Self::request(target, p.level, capped(&plain(p.message)).0, cx)?;
                json!({
                    "connection": p.connection,
                    "level": p.level.as_str(),
                })
            };
            let mut shown = shown;
            let text = plain(p.message);
            let (text, cut) = capped(&text);
            shown["message_bytes"] = json!(text.len());
            shown["truncated"] = json!(cut);
            Ok(ActionOutput::new(
                json!({"dry_run": true, "request": shown}),
            ))
        })
    }

    fn defaults(&self) -> ActionDefaults {
        // Three attempts, 15 s each, not idempotent.
        let mut d = ActionDefaults::default();
        d.max_attempts = ATTEMPTS;
        d.timeout_ms = ATTEMPT_TIMEOUT_MS;
        d
    }
}

/// The findings on a step's parameters as the file has them (placeholders not yet resolved):
/// members, types, the level and a connection that is neither `local` nor a target. Codes are
/// stable `param_*` strings; no finding holds a value.
fn validate_params(params: &Value, bound: impl Fn(&str) -> bool) -> Vec<ParamIssue> {
    let mut out = Vec::new();
    let Some(m) = params.as_object() else {
        return vec![ParamIssue::new("param_wrong_type", "")];
    };
    let at = |k: &str| format!("/{}", k.replace('~', "~0").replace('/', "~1"));
    for k in m.keys().filter(|k| !MEMBERS.contains(&k.as_str())) {
        out.push(ParamIssue::new("param_unknown_member", &at(k)));
    }
    for k in ["connection", "message"] {
        if !m.contains_key(k) {
            out.push(ParamIssue::new("param_missing", &at(k)));
        }
    }
    match m.get("connection") {
        None => {}
        Some(Value::String(c)) => {
            if !bound(c) {
                out.push(ParamIssue::new("param_connection_not_bound", "/connection"));
            }
        }
        Some(_) => out.push(ParamIssue::new("param_wrong_type", "/connection")),
    }
    match m.get("message") {
        None => {}
        Some(Value::String(_)) => {}
        Some(_) => out.push(ParamIssue::new("param_wrong_type", "/message")),
    }
    match m.get("level") {
        None => {}
        Some(Value::String(l)) => {
            if Level::parse(l).is_none() {
                out.push(ParamIssue::new("param_bad_value", "/level"));
            }
        }
        Some(_) => out.push(ParamIssue::new("param_wrong_type", "/level")),
    }
    out
}
