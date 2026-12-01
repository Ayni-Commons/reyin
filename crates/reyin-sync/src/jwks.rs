//! JWKS retrieval over HTTPS with caching and key rotation.
//!
//! A hosted hub often publishes its ticket-signing keys at an HTTPS URL. This
//! module fetches that document with a bounded HTTP/1.1 GET, caches it with
//! ETag/304 revalidation, honours Cache-Control max-age for the refresh cadence
//! and swaps the verifier's keys only after the new document parsed completely.
//! Redirects are not followed: configure the final URL.
//!
//! The fetcher trusts the bundled public roots by default (never
//! the operating-system store or `SSL_CERT_FILE`); the caller may pass private
//! roots in code. The URL goes through the endpoint policy (https only) and the
//! TLS configuration comes from the shared builder: TLS 1.3 only. The initial
//! fetch is bounded by a timeout and a size limit.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use reyin_channel::tls::{Trust, client_config};
use reyin_channel::{Endpoint, EndpointPolicy};
use rustls::ClientConfig;
use rustls::pki_types::CertificateDer;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::{TlsConnector, client::TlsStream};

use crate::error::SyncError;
use crate::tickets::{MAX_JWKS_BYTES, TicketVerifier};

/// Largest HTTP response header block accepted.
pub const MAX_HTTP_HEADER_BYTES: usize = 64 * 1024;
/// Default time budget for one fetch.
pub const DEFAULT_FETCH_TIMEOUT_SECS: u64 = 10;
/// Default refresh interval when the server sends no max-age.
pub const DEFAULT_REFRESH_SECS: u64 = 900;
/// Smallest refresh interval (prevents a hostile max-age from hammering).
pub const MIN_REFRESH_SECS: u64 = 60;
/// Largest refresh interval.
pub const MAX_REFRESH_SECS: u64 = 24 * 60 * 60;

/// One fetched JWKS document with its cache metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JwksDocument {
    /// The JWKS JSON.
    pub jwks: String,
    /// Cache-Control max-age in seconds, when present.
    pub max_age: Option<u64>,
    /// ETag for conditional revalidation, when present.
    pub etag: Option<String>,
}

/// The outcome of one conditional fetch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JwksFetch {
    /// A fresh document.
    Document(JwksDocument),
    /// The cached document is still current (ETag matched).
    NotModified,
}

/// A bounded HTTPS JWKS client.
pub struct JwksClient {
    config: Arc<ClientConfig>,
    timeout: Duration,
}

impl std::fmt::Debug for JwksClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JwksClient")
            .field("timeout", &self.timeout)
            .finish()
    }
}

impl JwksClient {
    /// Build a client that trusts the bundled public roots.
    pub fn new() -> Result<Self, SyncError> {
        Self::with_trust(Trust::PublicRoots)
    }

    /// Build a client that trusts exactly the supplied roots (tests, a private
    /// CA the application owns). Roots are supplied in code, never by the environment.
    pub fn with_root_certificates(
        certificates: Vec<CertificateDer<'static>>,
    ) -> Result<Self, SyncError> {
        Self::with_trust(Trust::Roots(certificates))
    }

    fn with_trust(trust: Trust) -> Result<Self, SyncError> {
        Ok(Self {
            config: client_config(trust)?,
            timeout: Duration::from_secs(DEFAULT_FETCH_TIMEOUT_SECS),
        })
    }

    /// Override the per-fetch time budget.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Fetch a JWKS document, sending If-None-Match when an ETag is known.
    pub async fn fetch(&self, url: &str, etag: Option<&str>) -> Result<JwksFetch, SyncError> {
        let endpoint = EndpointPolicy::check_http(url, false)?;
        let response = tokio::time::timeout(self.timeout, self.get(&endpoint, etag))
            .await
            .map_err(|_| SyncError::Connection("JWKS fetch timed out".to_string()))??;
        match response.status {
            304 => Ok(JwksFetch::NotModified),
            200 => {
                let body = response.body;
                if body.is_empty() {
                    return Err(SyncError::InvalidData("JWKS response is empty".to_string()));
                }
                if body.len() > MAX_JWKS_BYTES {
                    return Err(SyncError::InvalidData(format!(
                        "JWKS response is {} bytes, limit {MAX_JWKS_BYTES}",
                        body.len()
                    )));
                }
                let jwks = String::from_utf8(body).map_err(|_| {
                    SyncError::InvalidData("JWKS response is not UTF-8".to_string())
                })?;
                Ok(JwksFetch::Document(JwksDocument {
                    jwks,
                    max_age: response.max_age,
                    etag: response.etag,
                }))
            }
            300..=399 => Err(SyncError::Unsupported(
                "JWKS redirects are not followed; configure the final URL".to_string(),
            )),
            status => Err(SyncError::Auth(format!(
                "JWKS endpoint returned HTTP {status}"
            ))),
        }
    }

    async fn get(&self, endpoint: &Endpoint, etag: Option<&str>) -> Result<Response, SyncError> {
        if !endpoint.is_tls() {
            // http is allowed by the policy at a loopback address only; the JWKS
            // document is key material, so it is https or nothing.
            return Err(reyin_channel::ChannelError::UnsupportedScheme(
                "the JWKS URL must use https",
            )
            .into());
        }
        let host = endpoint.host_text();
        let target = endpoint.path_and_query().to_string();
        let tcp = TcpStream::connect(endpoint.authority())
            .await
            .map_err(|error| SyncError::Connection(format!("JWKS connect: {error}")))?;
        let server_name = endpoint.server_name()?;
        let connector = TlsConnector::from(self.config.clone());
        let mut stream = connector
            .connect(server_name, tcp)
            .await
            .map_err(|error| SyncError::Connection(format!("JWKS TLS: {error}")))?;
        let mut request = format!(
            "GET {target} HTTP/1.1\r\nHost: {host}\r\nAccept: application/json\r\nUser-Agent: reyin-sync/0.1\r\nConnection: close\r\n"
        );
        if let Some(etag) = etag {
            request.push_str(&format!("If-None-Match: {etag}\r\n"));
        }
        request.push_str("\r\n");
        stream
            .write_all(request.as_bytes())
            .await
            .map_err(|error| SyncError::Connection(format!("JWKS request: {error}")))?;
        stream
            .flush()
            .await
            .map_err(|error| SyncError::Connection(format!("JWKS request: {error}")))?;
        read_response(&mut stream).await
    }
}

/// Where JWKS keys come from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JwksSource {
    /// An HTTPS URL, revalidated with an ETag.
    Url(String),
    /// A local file, re-read on refresh.
    File(PathBuf),
}

impl JwksSource {
    /// Classify a configured JDKS source string.
    pub fn parse(source: &str) -> Self {
        let scheme_is = |scheme: &str| {
            source
                .get(..scheme.len())
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(scheme))
        };
        if scheme_is("https://") || scheme_is("http://") {
            Self::Url(source.to_string())
        } else {
            Self::File(PathBuf::from(source))
        }
    }

    /// The configured source string.
    pub fn as_str(&self) -> String {
        match self {
            Self::Url(url) => url.clone(),
            Self::File(path) => path.display().to_string(),
        }
    }
}

/// A background refresher that swaps the verifier's keys.
pub struct JwksRefresher {
    client: JwksClient,
    source: JwksSource,
    verifier: Arc<TicketVerifier>,
    interval: Mutex<Duration>,
    etag: Mutex<Option<String>>,
}

impl std::fmt::Debug for JwksRefresher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JwksRefresher")
            .field("source", &self.source)
            .finish()
    }
}

impl JwksRefresher {
    /// Build a refresher for one source and verifier.
    pub fn new(client: JwksClient, source: JwksSource, verifier: Arc<TicketVerifier>) -> Self {
        Self {
            client,
            source,
            verifier,
            interval: Mutex::new(Duration::from_secs(DEFAULT_REFRESH_SECS)),
            etag: Mutex::new(None),
        }
    }

    /// Seed the cached ETag from an initial fetch.
    pub fn with_etag(self, etag: Option<String>) -> Self {
        *self.etag.lock().expect("etag lock") = etag;
        self
    }

    /// The configured source.
    pub fn source(&self) -> &JwksSource {
        &self.source
    }

    /// Fetch now and replace the verifier keys. Returns the number of keys.
    ///
    /// A network or parse failure leaves the previous keys in place, so a
    /// transient outage does not break ticket verification.
    pub async fn refresh_once(&self) -> Result<usize, SyncError> {
        match &self.source {
            JwksSource::Url(url) => {
                let etag = self.etag.lock().expect("etag lock").clone();
                match self.client.fetch(url, etag.as_deref()).await? {
                    JwksFetch::NotModified => Ok(self.verifier.key_ids().len()),
                    JwksFetch::Document(document) => {
                        let count = self.verifier.replace_from_jwks_json(&document.jwks)?;
                        *self.etag.lock().expect("etag lock") = document.etag;
                        let seconds = document
                            .max_age
                            .unwrap_or(DEFAULT_REFRESH_SECS)
                            .clamp(MIN_REFRESH_SECS, MAX_REFRESH_SECS);
                        *self.interval.lock().expect("interval lock") =
                            Duration::from_secs(seconds);
                        Ok(count)
                    }
                }
            }
            JwksSource::File(path) => {
                let jwks = read_file_bounded(path)?;
                self.verifier.replace_from_jwks_json(&jwks)
            }
        }
    }

    /// Refresh forever, sleeping the cached interval between attempts.
    pub async fn run(self: Arc<Self>) {
        loop {
            let _ = self.refresh_once().await;
            let interval = *self.interval.lock().expect("interval lock");
            tokio::time::sleep(interval).await;
        }
    }
}

fn read_file_bounded(path: &Path) -> Result<String, SyncError> {
    let metadata = std::fs::metadata(path)
        .map_err(|error| SyncError::Store(format!("JWKS file {}: {error}", path.display())))?;
    if metadata.len() > MAX_JWKS_BYTES as u64 {
        return Err(SyncError::InvalidData(format!(
            "JWKS file is {} bytes, limit {MAX_JWKS_BYTES}",
            metadata.len()
        )));
    }
    std::fs::read_to_string(path)
        .map_err(|error| SyncError::Store(format!("JWKS file {}: {error}", path.display())))
}

struct Response {
    status: u16,
    body: Vec<u8>,
    max_age: Option<u64>,
    etag: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Framing {
    Length(usize),
    Chunked,
    UntilClose,
}

struct ParsedHead {
    body_start: usize,
    status: u16,
    framing: Framing,
    max_age: Option<u64>,
    etag: Option<String>,
}

fn parse_head(buf: &[u8]) -> Result<Option<ParsedHead>, SyncError> {
    let Some(end) = find_bytes(buf, b"\r\n\r\n") else {
        return Ok(None);
    };
    let head = std::str::from_utf8(&buf[..end])
        .map_err(|_| SyncError::InvalidData("HTTP header is not UTF-8".to_string()))?;
    let mut lines = head.split("\r\n");
    let status_line = lines
        .next()
        .ok_or_else(|| SyncError::InvalidData("HTTP status line is missing".to_string()))?;
    let mut parts = status_line.split_whitespace();
    let version = parts.next().unwrap_or_default();
    if !version.starts_with("HTTP/1.") {
        return Err(SyncError::InvalidData(
            "unsupported HTTP version".to_string(),
        ));
    }
    let status: u16 = parts
        .next()
        .and_then(|value| value.parse().ok())
        .ok_or_else(|| SyncError::InvalidData("HTTP status is invalid".to_string()))?;
    let mut content_length = None;
    let mut chunked = false;
    let mut max_age = None;
    let mut etag = None;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let name = name.trim().to_ascii_lowercase();
        let value = value.trim();
        match name.as_str() {
            "content-length" => {
                content_length = Some(value.parse::<usize>().map_err(|_| {
                    SyncError::InvalidData("invalid HTTP content-length".to_string())
                })?);
            }
            "transfer-encoding" => {
                chunked = value
                    .split(',')
                    .any(|token| token.trim().eq_ignore_ascii_case("chunked"));
            }
            "etag" => etag = Some(value.to_string()),
            "cache-control" => {
                for directive in value.split(',') {
                    let directive = directive.trim();
                    if let Some(seconds) = directive.strip_prefix("max-age=") {
                        max_age = seconds.trim().parse().ok();
                    }
                }
            }
            _ => {}
        }
    }
    let framing = if chunked {
        Framing::Chunked
    } else if let Some(length) = content_length {
        Framing::Length(length)
    } else {
        Framing::UntilClose
    };
    Ok(Some(ParsedHead {
        body_start: end + 4,
        status,
        framing,
        max_age,
        etag,
    }))
}

async fn read_response(stream: &mut TlsStream<TcpStream>) -> Result<Response, SyncError> {
    let limit = MAX_HTTP_HEADER_BYTES + MAX_JWKS_BYTES + 16 * 1024;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 16 * 1024];
    let mut head = None;
    loop {
        if head.is_none() {
            match parse_head(&buf)? {
                Some(parsed) => head = Some(parsed),
                None if buf.len() > MAX_HTTP_HEADER_BYTES => {
                    return Err(SyncError::InvalidData(
                        "HTTP header exceeds the limit".to_string(),
                    ));
                }
                None => {}
            }
        }
        if let Some(head) = &head {
            let body = &buf[head.body_start..];
            if body_complete(head.framing, body)? {
                break;
            }
        }
        if buf.len() > limit {
            return Err(SyncError::InvalidData(
                "HTTP response exceeds the size limit".to_string(),
            ));
        }
        let read = stream
            .read(&mut chunk)
            .await
            .map_err(|error| SyncError::Connection(format!("JWKS read: {error}")))?;
        if read == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..read]);
    }
    let head = head
        .ok_or_else(|| SyncError::Connection("JWKS response ended before headers".to_string()))?;
    let raw = &buf[head.body_start.min(buf.len())..];
    let body = match head.framing {
        Framing::Length(length) => {
            if length > MAX_JWKS_BYTES {
                return Err(SyncError::InvalidData(format!(
                    "HTTP body is {length} bytes, limit {MAX_JWKS_BYTES}"
                )));
            }
            if raw.len() < length {
                return Err(SyncError::Connection("HTTP body is truncated".to_string()));
            }
            raw[..length].to_vec()
        }
        Framing::Chunked => decode_chunked(raw)?
            .ok_or_else(|| SyncError::Connection("chunked body is truncated".to_string()))?,
        Framing::UntilClose => {
            if raw.len() > MAX_JWKS_BYTES {
                return Err(SyncError::InvalidData(format!(
                    "HTTP body is {} bytes, limit {MAX_JWKS_BYTES}",
                    raw.len()
                )));
            }
            raw.to_vec()
        }
    };
    Ok(Response {
        status: head.status,
        body,
        max_age: head.max_age,
        etag: head.etag,
    })
}

fn body_complete(framing: Framing, body: &[u8]) -> Result<bool, SyncError> {
    match framing {
        Framing::Length(length) => {
            if length > MAX_JWKS_BYTES {
                return Err(SyncError::InvalidData(format!(
                    "HTTP body is {length} bytes, limit {MAX_JWKS_BYTES}"
                )));
            }
            Ok(body.len() >= length)
        }
        Framing::Chunked => Ok(decode_chunked(body)?.is_some()),
        Framing::UntilClose => Ok(false),
    }
}

/// Decode a chunked body; None means more bytes are needed.
fn decode_chunked(raw: &[u8]) -> Result<Option<Vec<u8>>, SyncError> {
    let mut out = Vec::new();
    let mut position = 0usize;
    loop {
        let Some(relative) = find_bytes(&raw[position..], b"\r\n") else {
            return Ok(None);
        };
        let line_end = position + relative;
        let size_text = std::str::from_utf8(&raw[position..line_end])
            .map_err(|_| SyncError::InvalidData("chunk size is not UTF-8".to_string()))?;
        let size_text = size_text.split(';').next().unwrap_or_default().trim();
        let size = usize::from_str_radix(size_text, 16)
            .map_err(|_| SyncError::InvalidData("invalid chunk size".to_string()))?;
        position = line_end + 2;
        if size == 0 {
            return Ok(Some(out));
        }
        if out.len().saturating_add(size) > MAX_JWKS_BYTES {
            return Err(SyncError::InvalidData(format!(
                "chunked body exceeds {MAX_JWKS_BYTES} bytes"
            )));
        }
        if raw.len() < position + size + 2 {
            return Ok(None);
        }
        out.extend_from_slice(&raw[position..position + size]);
        position += size + 2;
    }
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};
    use serde_json::json;
    use sha2::{Digest, Sha256};

    fn b64(data: &[u8]) -> String {
        const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let mut out = String::new();
        let mut buffer = 0u32;
        let mut bits = 0u32;
        for byte in data {
            buffer = (buffer << 8) | u32::from(*byte);
            bits += 8;
            while bits >= 6 {
                bits -= 6;
                out.push(ALPHABET[((buffer >> bits) & 63) as usize] as char);
            }
        }
        if bits > 0 {
            buffer <<= 6 - bits;
            out.push(ALPHABET[(buffer & 63) as usize] as char);
        }
        out
    }

    fn jwks(key: &SigningKey) -> String {
        json!({"keys": [{"kty": "OKP", "crv": "Ed25519", "kid": "k1", "x": b64(key.verifying_key().as_bytes())}]})
            .to_string()
    }

    fn ticket(
        key: &SigningKey,
        device: &SigningKey,
        workspace: crate::ids::WorkspaceId,
        now: i64,
    ) -> String {
        let digest = Sha256::digest(device.verifying_key().as_bytes());
        let header = b64(serde_json::to_string(&json!({"alg": "EdDSA", "kid": "k1"}))
            .unwrap()
            .as_bytes());
        let claims = json!({
            "aud": "hub.example",
            "sub": digest.iter().map(|b| format!("{b:02x}")).collect::<String>(),
            "ws": workspace.to_string(),
            "jti": "ticket-1",
            "exp": now + 600
        });
        let payload = b64(serde_json::to_string(&claims).unwrap().as_bytes());
        let signed = format!("{header}.{payload}");
        let signature = key.sign(signed.as_bytes());
        format!("{signed}.{}", b64(&signature.to_bytes()))
    }

    #[test]
    fn parses_content_length_and_cache_headers() {
        let raw = b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nETag: \"abc\"\r\nCache-Control: public, max-age=120\r\n\r\nhello";
        let head = parse_head(raw).unwrap().unwrap();
        assert_eq!(head.status, 200);
        assert_eq!(head.body_start, raw.len() - 5);
        assert_eq!(head.framing, Framing::Length(5));
        assert_eq!(head.max_age, Some(120));
        assert_eq!(head.etag.as_deref(), Some("\"abc\""));
        assert!(body_complete(head.framing, &raw[head.body_start..]).unwrap());
    }

    #[test]
    fn decodes_chunked_bodies_and_reports_partial_input() {
        let body = b"5\r\nhello\r\n0\r\n";
        assert_eq!(decode_chunked(body).unwrap(), Some(b"hello".to_vec()));
        assert_eq!(decode_chunked(&body[..6]).unwrap(), None);
        let malformed = b"zz\r\n";
        assert!(decode_chunked(malformed).is_err());
        let oversized = format!("{:x}\r\n", MAX_JWKS_BYTES + 1);
        assert!(decode_chunked(oversized.as_bytes()).is_err());
    }

    #[test]
    fn rejects_oversized_headers_and_bodies() {
        let header = vec![b'a'; MAX_HTTP_HEADER_BYTES + 1];
        assert!(parse_head(&header).unwrap().is_none());
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
            MAX_JWKS_BYTES + 1
        );
        let parsed = parse_head(response.as_bytes()).unwrap().unwrap();
        assert!(body_complete(parsed.framing, &[]).is_err());
    }

    #[test]
    fn refuses_a_non_https_source() {
        let client = JwksClient::with_root_certificates(Vec::new()).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let error = runtime
            .block_on(client.fetch("http://example.invalid/jwks", None))
            .unwrap_err()
            .to_string();
        assert!(error.contains("https"), "{error}");
    }

    #[test]
    fn plaintext_jwks_urls_are_channel_refusals() {
        let client = JwksClient::with_root_certificates(Vec::new()).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        for url in [
            "http://127.0.0.1:9/jwks",
            "http://example.com/jwks",
            "HTTP://localhost/x",
        ] {
            let error = runtime.block_on(client.fetch(url, None)).unwrap_err();
            assert!(
                matches!(error, SyncError::InsecureChannel(_)),
                "{url}: {error:?}"
            );
        }
    }

    #[test]
    fn source_scheme_is_classified_case_insensitively() {
        for text in [
            "https://hub.example/jwks",
            "HTTPS://hub.example/jwks",
            "Http://127.0.0.1/j",
        ] {
            assert!(
                matches!(JwksSource::parse(text), JwksSource::Url(_)),
                "{text}"
            );
        }
        assert!(matches!(
            JwksSource::parse("/etc/reyin/jwks.json"),
            JwksSource::File(_)
        ));
        assert!(matches!(JwksSource::parse("héllo"), JwksSource::File(_)));
    }

    #[test]
    fn refreshes_keys_from_a_local_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("jwks.json");
        let first = SigningKey::from_bytes(&[1u8; 32]);
        std::fs::write(&path, jwks(&first)).unwrap();
        let verifier = Arc::new(
            crate::tickets::TicketVerifier::from_jwks_json(&jwks(&first), "hub.example").unwrap(),
        );
        let refresher = JwksRefresher::new(
            JwksClient::with_root_certificates(Vec::new()).unwrap(),
            JwksSource::File(path.clone()),
            Arc::clone(&verifier),
        );
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let second = SigningKey::from_bytes(&[2u8; 32]);
        std::fs::write(&path, jwks(&second)).unwrap();
        assert_eq!(runtime.block_on(refresher.refresh_once()).unwrap(), 1);
        let device = SigningKey::from_bytes(&[3u8; 32]);
        let now = 1_000;
        let workspace = crate::ids::WorkspaceId::random();
        assert!(
            verifier
                .verify(
                    &ticket(&second, &device, workspace, now),
                    device.verifying_key().as_bytes(),
                    now,
                    Some(workspace)
                )
                .is_ok()
        );
        assert!(
            verifier
                .verify(
                    &ticket(&first, &device, workspace, now),
                    device.verifying_key().as_bytes(),
                    now,
                    Some(workspace)
                )
                .is_err()
        );
    }

    #[tokio::test]
    async fn fetches_over_https_and_revalidates_with_etag() {
        use tokio::net::TcpListener;
        use tokio_rustls::TlsAcceptor;

        let certified = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_string()]).unwrap();
        let certificate = certified.cert.der().clone();
        let key = certified.key_pair.serialize_der();
        let server_config = crate::transport::server_tls_config(certificate.to_vec(), key).unwrap();
        let acceptor = TlsAcceptor::from(server_config);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let first = SigningKey::from_bytes(&[4u8; 32]);
        let second = SigningKey::from_bytes(&[5u8; 32]);
        let document = jwks(&second);
        let server = tokio::spawn(async move {
            for _attempt in 0..2 {
                let (stream, _) = listener.accept().await.unwrap();
                let mut stream = acceptor.accept(stream).await.unwrap();
                let mut buf = vec![0u8; 4096];
                let read = stream.read(&mut buf).await.unwrap();
                let request = String::from_utf8_lossy(&buf[..read]).to_string();
                let response = if request.contains("If-None-Match: \"v1\"") {
                    "HTTP/1.1 304 Not Modified\r\nETag: \"v1\"\r\n\r\n".to_string()
                } else {
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nETag: \"v1\"\r\nCache-Control: max-age=120\r\n\r\n{document}",
                        document.len()
                    )
                };
                stream.write_all(response.as_bytes()).await.unwrap();
                stream.shutdown().await.unwrap();
            }
        });
        let client = JwksClient::with_root_certificates(vec![certificate]).unwrap();
        let url = format!("https://{address}/.well-known/jwks.json");
        let verifier = Arc::new(
            crate::tickets::TicketVerifier::from_jwks_json(&jwks(&first), "hub.example").unwrap(),
        );
        let refresher = JwksRefresher::new(client, JwksSource::Url(url), Arc::clone(&verifier));
        assert_eq!(refresher.refresh_once().await.unwrap(), 1);
        assert_eq!(refresher.refresh_once().await.unwrap(), 1);
        server.await.unwrap();
        // the first key was replaced by the fetched key
        let device = SigningKey::from_bytes(&[6u8; 32]);
        let now = 1_000;
        let workspace = crate::ids::WorkspaceId::random();
        assert!(
            verifier
                .verify(
                    &ticket(&second, &device, workspace, now),
                    device.verifying_key().as_bytes(),
                    now,
                    Some(workspace)
                )
                .is_ok()
        );
        assert!(
            verifier
                .verify(
                    &ticket(&first, &device, workspace, now),
                    device.verifying_key().as_bytes(),
                    now,
                    Some(workspace)
                )
                .is_err()
        );
    }
}
