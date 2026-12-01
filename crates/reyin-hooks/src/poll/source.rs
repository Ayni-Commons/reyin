//! The poll source: what one list call asks and what a page gives back (HK-P3 to HK-P5).
//!
//! Everything in a response is untrusted. The preset source checks the size, the content type
//! and the shape **before** it keeps anything: a JSON document under the size cap with the item
//! list where the preset says, items that are objects with a usable id and a version that is a
//! strict RFC 3339 time that is not far in the future. A bad item is counted and skipped; a bad
//! document fails the page (`PollError::Decode`) and the cursor does not move.
//!
//! A cursor or a page token never chooses the host or the path: the URL is built from the
//! connection's endpoint and the preset's list path, and the cursor and the token are only
//! encoded query values. A `Link` header target must be the same host, port and path as the
//! request; only its page token is read, and the URL is built again from our own parts.

use std::fmt;
use std::time::Duration;

use bytes::Bytes;
use reyin_flow::{BoxFuture, Timestamp, parse_rfc3339_secs};
use serde_json::Value;
use url::Url;

use super::cursor::Cursor;
use super::error::{PollConfigError, PollError};
use crate::client::{GuardedClient, HttpError, Method, Request, Response};
use crate::egress::UrlBuilder;
use crate::preset::{Pagination, PollPreset};
use crate::types::ConnectionId;

/// The largest response body the poll reads, whatever the client cap is.
pub const MAX_PAGE_BYTES: usize = 1 << 20;
/// The most items one page may carry.
pub const MAX_ITEMS_PER_PAGE: usize = 1000;
/// The largest item, serialised.
pub const MAX_ITEM_BYTES: usize = 256 * 1024;
/// The longest item id.
pub const MAX_ID_BYTES: usize = 128;
/// The longest page token.
pub const MAX_TOKEN_BYTES: usize = 512;
/// An item version more than this far ahead of the clock is refused (it would push the cursor
/// past real items).
pub const MAX_FUTURE_SKEW_SECS: i64 = reyin_flow::MAX_FUTURE_VERSION_SECS;
/// The cursor never goes past `now` plus this much, whatever the items say: one item dated
/// ahead (a platform clock error) must not move the cursor into the future and hide the real
/// orders updated before that time.
pub const CURSOR_SKEW_SECS: i64 = 60;

/// A page token: none for the first page, a number or an opaque token after it.
#[derive(Clone, PartialEq, Eq, Default)]
pub enum PageToken {
    /// The first page.
    #[default]
    First,
    /// A page number (page pagination), at least 2.
    Page(u32),
    /// An opaque token from a `Link` header (`[A-Za-z0-9_.~=-]`, at most 512 bytes).
    Link(String),
}

impl fmt::Debug for PageToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::First => f.write_str("PageToken::First"),
            Self::Page(n) => write!(f, "PageToken::Page({n})"),
            Self::Link(t) => write!(f, "PageToken::Link({} bytes)", t.len()),
        }
    }
}

/// One list call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PollRequest {
    /// The committed (or starting) cursor.
    pub since: Cursor,
    /// How far before `since` the list starts (late-updating items).
    pub overlap: Duration,
    /// The page.
    pub page: PageToken,
    /// The page size asked for (the source clamps it to the preset's bounds).
    pub page_size: u32,
}

/// One item of a page.
#[derive(Clone, PartialEq, Eq)]
pub struct PollItem {
    /// The platform's id of the object.
    pub id: String,
    /// The platform's version of the object (its update time, RFC 3339).
    pub version: String,
    /// The object as received, serialised JSON.
    pub payload: Bytes,
}

impl fmt::Debug for PollItem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PollItem")
            .field("payload_len", &self.payload.len())
            .finish_non_exhaustive()
    }
}

/// One page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PollPage {
    /// The usable items.
    pub items: Vec<PollItem>,
    /// Items skipped because they could not be keyed.
    pub rejected: u32,
    /// The next page, when there is one.
    pub next: Option<PageToken>,
    /// The cursor after this page: never before the request's `since`.
    pub high_water: Cursor,
}

/// A source of items.
pub trait PollSource: Send + Sync {
    /// Fetches one page through the guarded client.
    ///
    /// # Errors
    ///
    /// [`PollError`].
    fn fetch<'a>(
        &'a self,
        client: &'a GuardedClient,
        request: PollRequest,
        now: Timestamp,
    ) -> BoxFuture<'a, Result<PollPage, PollError>>;

    /// The cursor to start from when none is stored: `lookback` before `now`.
    fn start_cursor(&self, now: Timestamp, lookback: Duration) -> Cursor;

    /// Whether a stored cursor is usable. A cursor that is not (a damaged store) is replaced by
    /// a start cursor; the dedupe table absorbs the items listed again.
    fn accepts_cursor(&self, cursor: &Cursor) -> bool {
        let _ = cursor;
        true
    }

    /// Whether pages come oldest first. Only then may a run that stopped at its caps commit the
    /// cursor of what it saw; otherwise the cursor stays and the next run lists again (nothing
    /// is skipped). The default is `false`.
    fn ascending(&self) -> bool {
        false
    }
}

/// Where a connection's API lives: a host name (never taken from a response), an optional
/// port and the API version of the preset path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PollEndpoint {
    host: String,
    port: Option<u16>,
    api_version: Option<String>,
}

impl PollEndpoint {
    /// An endpoint. The host is checked again when the URL is built.
    ///
    /// # Errors
    ///
    /// [`PollConfigError::Endpoint`] for an api version outside `[A-Za-z0-9._-]{1,32}` or a
    /// host that is not a bare name.
    pub fn new(
        host: &str,
        port: Option<u16>,
        api_version: Option<&str>,
    ) -> Result<Self, PollConfigError> {
        let host_ok = !host.is_empty()
            && host.len() <= 253
            && host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'));
        let ver_ok = api_version.is_none_or(|v| {
            !v.is_empty()
                && v.len() <= 32
                && v != "."
                && v != ".."
                && v.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        });
        if !host_ok || !ver_ok {
            return Err(PollConfigError::Endpoint);
        }
        Ok(Self {
            host: host.to_ascii_lowercase(),
            port,
            api_version: api_version.map(str::to_owned),
        })
    }
}

/// The generic source driven by a preset's `poll` section.
pub struct PresetPollSource {
    connection: ConnectionId,
    endpoint: PollEndpoint,
    poll: PollPreset,
    segments: Vec<String>,
}

impl fmt::Debug for PresetPollSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PresetPollSource")
            .field("connection", &self.connection)
            .finish_non_exhaustive()
    }
}

impl PresetPollSource {
    /// A source for `connection` at `endpoint`.
    ///
    /// # Errors
    ///
    /// [`PollConfigError::Endpoint`] when the path has an `{api_version}` placeholder and the
    /// endpoint has no version.
    pub fn new(
        connection: ConnectionId,
        endpoint: PollEndpoint,
        poll: PollPreset,
    ) -> Result<Self, PollConfigError> {
        if poll.pagination == Pagination::Page && poll.page_param.is_none() {
            return Err(PollConfigError::NoPoll);
        }
        let path = if poll.list_path.contains("{api_version}") {
            let v = endpoint
                .api_version
                .as_deref()
                .ok_or(PollConfigError::Endpoint)?;
            poll.list_path.replace("{api_version}", v)
        } else {
            poll.list_path.clone()
        };
        let segments: Vec<String> = path
            .split('/')
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        if segments.is_empty() || segments.iter().any(|s| s == "." || s == "..") {
            return Err(PollConfigError::Endpoint);
        }
        Ok(Self {
            connection,
            endpoint,
            poll,
            segments,
        })
    }

    fn expected_path(&self) -> String {
        let mut p = String::new();
        for s in &self.segments {
            p.push('/');
            p.push_str(s);
        }
        p
    }

    fn token_param(&self) -> &str {
        self.poll.page_param.as_deref().unwrap_or("page_info")
    }

    fn page_size(&self, asked: u32) -> u32 {
        asked.clamp(1, self.poll.page_size.max)
    }

    fn build(&self, req: &PollRequest) -> Result<Request, PollError> {
        let mut b = UrlBuilder::new(&self.endpoint.host);
        if let Some(p) = self.endpoint.port {
            b = b.port(p);
        }
        for s in &self.segments {
            b = b.path_segment(s);
        }
        let size = self.page_size(req.page_size).to_string();
        b = b.query_pair(&self.poll.page_size_param, &size);
        match (&req.page, self.poll.pagination) {
            (PageToken::Link(t), Pagination::LinkHeader) => {
                // A platform that pages by `Link` refuses a lower bound next to the token.
                b = b.query_pair(self.token_param(), t);
            }
            (page, _) => {
                let secs = cursor_secs(&req.since).ok_or(PollError::Decode)?;
                let from =
                    secs.saturating_sub(i64::try_from(req.overlap.as_secs()).unwrap_or(i64::MAX));
                b = b.query_pair(&self.poll.since_param, &format_utc(from.max(0)));
                if let (PageToken::Page(n), Some(name)) = (page, self.poll.page_param.as_deref()) {
                    b = b.query_pair(name, &n.to_string());
                }
            }
        }
        let url = b
            .build()
            .map_err(|e| PollError::from(HttpError::Policy(e)))?;
        Request::new(Method::GET, url).map_err(PollError::from)
    }

    /// The token of the `rel="next"` entry, after the target was checked against our own URL.
    fn next_link(&self, resp: &Response) -> Result<Option<PageToken>, PollError> {
        let mut joined = String::new();
        for v in resp.headers.get_all("link") {
            let s = v.to_str().map_err(|_| PollError::Decode)?;
            if !joined.is_empty() {
                joined.push(',');
            }
            joined.push_str(s);
        }
        let Some(target) = find_next(&joined) else {
            return Ok(None);
        };
        let url = Url::parse(target).map_err(|_| PollError::Decode)?;
        let port = self.endpoint.port.unwrap_or(443);
        let ok = url.scheme() == "https"
            && url
                .host_str()
                .is_some_and(|h| h.eq_ignore_ascii_case(&self.endpoint.host))
            && url.port_or_known_default() == Some(port)
            && url.username().is_empty()
            && url.password().is_none()
            && url.fragment().is_none()
            && url.path() == self.expected_path();
        if !ok {
            return Err(PollError::Decode);
        }
        let name = self.token_param();
        let token = url
            .query_pairs()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.into_owned());
        match token {
            None => Ok(None),
            Some(t) if valid_token(&t) => Ok(Some(PageToken::Link(t))),
            Some(_) => Err(PollError::Decode),
        }
    }

    fn parse(
        &self,
        resp: &Response,
        req: &PollRequest,
        now: Timestamp,
    ) -> Result<PollPage, PollError> {
        let ct_ok = resp
            .headers
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| {
                let v = v.trim().to_ascii_lowercase();
                v.starts_with("application/json") || v.starts_with("application/problem+json")
            });
        if !ct_ok || resp.body.len() > MAX_PAGE_BYTES {
            return Err(PollError::Decode);
        }
        let doc: Value = serde_json::from_slice(&resp.body).map_err(|_| PollError::Decode)?;
        let list = if self.poll.items_pointer.is_empty() {
            Some(&doc)
        } else {
            doc.pointer(&self.poll.items_pointer)
        };
        let Some(Value::Array(list)) = list else {
            return Err(PollError::Decode);
        };
        if list.len() > MAX_ITEMS_PER_PAGE {
            return Err(PollError::Decode);
        }
        let since = cursor_secs(&req.since).ok_or(PollError::Decode)?;
        let ceiling = now.as_millis() / 1000 + MAX_FUTURE_SKEW_SECS;
        let mut high = since;
        let clamp = (now.as_millis() / 1000 + CURSOR_SKEW_SECS).max(since);
        let mut items = Vec::with_capacity(list.len());
        let mut rejected = 0u32;
        for item in list {
            match self.item(item, ceiling) {
                Some((it, secs)) => {
                    high = high.max(secs.min(clamp));
                    items.push(it);
                }
                None => rejected += 1,
            }
        }
        let next = match self.poll.pagination {
            Pagination::LinkHeader => self.next_link(resp)?,
            Pagination::Page => {
                let size = usize::try_from(self.page_size(req.page_size)).unwrap_or(usize::MAX);
                if list.len() >= size {
                    let n = match req.page {
                        PageToken::Page(n) => n,
                        _ => 1,
                    };
                    n.checked_add(1).map(PageToken::Page)
                } else {
                    None
                }
            }
        };
        let high_water = Cursor::from_formatted(format_utc(high));
        Ok(PollPage {
            items,
            rejected,
            next,
            high_water,
        })
    }

    fn item(&self, v: &Value, ceiling: i64) -> Option<(PollItem, i64)> {
        if !v.is_object() {
            return None;
        }
        let id = match v.pointer(&self.poll.id_pointer)? {
            Value::String(s) => s.clone(),
            Value::Number(n) if n.is_i64() || n.is_u64() => n.to_string(),
            _ => return None,
        };
        if id.is_empty()
            || id.len() > MAX_ID_BYTES
            || !id.bytes().all(|b| (0x21..=0x7e).contains(&b))
        {
            return None;
        }
        let version = v.pointer(&self.poll.version_pointer)?.as_str()?.to_owned();
        // A `*_gmt` field is UTC by its name and may come without an offset.
        let secs = parse_rfc3339_secs(&version).or_else(|| {
            self.poll
                .version_pointer
                .ends_with("_gmt")
                .then(|| parse_rfc3339_secs(&format!("{version}Z")))
                .flatten()
        })?;
        if secs > ceiling || version.len() > 64 {
            return None;
        }
        let payload = serde_json::to_vec(v).ok()?;
        if payload.len() > MAX_ITEM_BYTES {
            return None;
        }
        Some((
            PollItem {
                id,
                version,
                payload: Bytes::from(payload),
            },
            secs,
        ))
    }
}

impl PollSource for PresetPollSource {
    fn fetch<'a>(
        &'a self,
        client: &'a GuardedClient,
        request: PollRequest,
        now: Timestamp,
    ) -> BoxFuture<'a, Result<PollPage, PollError>> {
        Box::pin(async move {
            let req = self.build(&request)?;
            let resp = client
                .send(req, &self.connection)
                .await
                .map_err(PollError::from)?;
            if matches!(resp.status.as_u16(), 401 | 403) {
                return Err(PollError::CredentialRejected);
            }
            let resp = resp.error_for_status().map_err(PollError::from)?;
            self.parse(&resp, &request, now)
        })
    }

    fn start_cursor(&self, now: Timestamp, lookback: Duration) -> Cursor {
        let secs = (now.as_millis() / 1000)
            .saturating_sub(i64::try_from(lookback.as_secs()).unwrap_or(i64::MAX));
        Cursor::from_formatted(format_utc(secs.max(0)))
    }

    fn accepts_cursor(&self, cursor: &Cursor) -> bool {
        cursor_secs(cursor).is_some()
    }
}

fn valid_token(t: &str) -> bool {
    !t.is_empty()
        && t.len() <= MAX_TOKEN_BYTES
        && t.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'~' | b'=' | b'-'))
}

/// The target of the first `rel="next"` entry of a `Link` header value.
fn find_next(h: &str) -> Option<&str> {
    let mut rest = h;
    while let Some(start) = rest.find('<') {
        let after = &rest[start + 1..];
        let end = after.find('>')?;
        let target = &after[..end];
        let tail = &after[end + 1..];
        let (params, remaining) = match tail.find(",") {
            Some(i) if tail[i + 1..].trim_start().starts_with('<') => (&tail[..i], &tail[i + 1..]),
            _ => (tail, ""),
        };
        let is_next = params.split(';').any(|p| {
            let p = p.trim().to_ascii_lowercase();
            p == "rel=\"next\"" || p == "rel=next"
        });
        if is_next {
            return Some(target);
        }
        rest = remaining;
    }
    None
}

fn cursor_secs(c: &Cursor) -> Option<i64> {
    parse_rfc3339_secs(c.as_str())
}

// ---- time ---------------------------------------------------------------------------------------

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Formats UTC seconds as `YYYY-MM-DDTHH:MM:SSZ`.
pub(crate) fn format_utc(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_and_parse_round_trip() {
        // The parser itself is tested in `reyin_flow`; here it is the cursor's other half.
        assert_eq!(format_utc(1_700_000_000), "2023-11-14T22:13:20Z");
        for secs in [0, 86_399, 951_782_400, 1_709_251_200, 4_102_444_800] {
            assert_eq!(parse_rfc3339_secs(&format_utc(secs)), Some(secs));
        }
    }

    #[test]
    fn link_header_parsing() {
        let h =
            r#"<https://a/x?page_info=P1>; rel="previous", <https://a/x?page_info=N2>; rel="next""#;
        assert_eq!(find_next(h), Some("https://a/x?page_info=N2"));
        assert_eq!(find_next(r#"<https://a/x>; rel="previous""#), None);
        assert_eq!(find_next("garbage"), None);
        assert_eq!(find_next("<unterminated"), None);
    }
}
