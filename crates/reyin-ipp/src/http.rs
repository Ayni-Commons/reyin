//! Bounded HTTP/1.1 serving and routing for the IPP endpoint.
#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::convert::Infallible;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use http::{Method, Request, Response, StatusCode, header};
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use reyin_channel::EndpointPolicy;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpListener;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// Default maximum request-body (document) bytes.
pub const MAX_BODY: usize = 64 * 1024 * 1024;
/// Default per-connection deadline.
pub const CONNECTION_DEADLINE: Duration = Duration::from_secs(120);
/// Default cap on open connections across every listener of one server.
/// With [`MAX_BODY`] it bounds the request bodies one server buffers at once to
/// 32 × 64 MiB = 2 GiB, whatever the number of client addresses.
pub const MAX_CONNECTIONS: usize = 32;

/// What every listener of one server shares: the `Host` allow list of the browser
/// guard and the server-wide connection budget.
///
/// The allow list is derived from the server configuration when the server starts
/// (`localhost`, `127.0.0.1`, `[::1]` and the configured host name) and, per
/// connection, from the address the listener is bound to and the address the
/// client reached; nothing in it is stored beyond the server's lifetime.
#[derive(Clone, Debug)]
pub struct ServerGuard {
    names: Vec<String>,
    addrs: Vec<IpAddr>,
    connections: Arc<Semaphore>,
}

impl ServerGuard {
    /// A guard that admits `localhost`, `127.0.0.1`, `[::1]` and `hostname` as the
    /// `Host`, and at most `max_connections` open connections (at least one).
    pub fn new(hostname: &str, max_connections: usize) -> Self {
        let mut guard = Self {
            names: vec!["localhost".to_string()],
            addrs: vec![
                IpAddr::from([127, 0, 0, 1]),
                IpAddr::V6(std::net::Ipv6Addr::LOCALHOST),
            ],
            connections: Arc::new(Semaphore::new(max_connections.max(1))),
        };
        let hostname = hostname.trim();
        let literal = hostname
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
            .unwrap_or(hostname);
        if let Ok(ip) = literal.parse::<IpAddr>() {
            guard.add_addr(ip);
        } else if !hostname.is_empty() {
            let name = hostname.to_ascii_lowercase();
            if !guard.names.contains(&name) {
                guard.names.push(name);
            }
        }
        guard
    }

    /// Admit `ip` as a `Host` address literal too (a bound or reached address). The
    /// unspecified address (`0.0.0.0`, `::`) is never admitted.
    fn add_addr(&mut self, ip: IpAddr) {
        let ip = ip.to_canonical();
        if !ip.is_unspecified() && !self.addrs.contains(&ip) {
            self.addrs.push(ip);
        }
    }

    /// Whether a request's `Host` value names this server: an allowed name or
    /// address literal, with or without a port. A missing value is refused.
    pub fn host_allowed(&self, host: Option<&str>) -> bool {
        let Some(host) = host else {
            return false;
        };
        let digits = |port: &str| !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit());
        if let Some(rest) = host.strip_prefix('[') {
            // `[::1]` or `[::1]:8631`: only an IPv6 literal may be bracketed
            let inside = match rest.split_once(']') {
                Some((inside, "")) => inside,
                Some((inside, after)) if after.strip_prefix(':').is_some_and(digits) => inside,
                _ => return false,
            };
            return inside
                .parse::<std::net::Ipv6Addr>()
                .is_ok_and(|ip| self.addrs.contains(&IpAddr::V6(ip).to_canonical()));
        }
        let name = match host.rsplit_once(':') {
            Some((name, port)) if digits(port) => name,
            Some(_) => return false,
            None => host,
        };
        // an IPv6 literal must be bracketed (RFC 3986): `::1:8631` is malformed
        if name.is_empty() || name.contains(':') {
            return false;
        }
        match name.parse::<IpAddr>() {
            Ok(ip) => self.addrs.contains(&ip.to_canonical()),
            Err(_) => self
                .names
                .iter()
                .any(|allowed| allowed.eq_ignore_ascii_case(name)),
        }
    }

    /// The browser guard: refuse any request that carries an `Origin` header
    /// (a browser sent it, `null` included), and any request whose `Host` (or the
    /// authority of an absolute-form target) is missing, repeated or not an allowed
    /// name. Called before routing, before any of the body is read.
    fn admits<B>(&self, request: &Request<B>) -> bool {
        let headers = request.headers();
        if headers.contains_key(header::ORIGIN) {
            return false;
        }
        let mut hosts = headers.get_all(header::HOST).iter();
        let host = match (hosts.next(), hosts.next()) {
            (Some(value), None) => value.to_str().ok(),
            _ => None,
        };
        if !self.host_allowed(host) {
            return false;
        }
        match request.uri().authority() {
            Some(authority) => self.host_allowed(Some(authority.as_str())),
            None => true,
        }
    }

    /// The guard for one accepted connection: this guard plus the addresses the
    /// listener is bound to and the client reached.
    fn for_connection(&self, bound: Option<IpAddr>, reached: Option<IpAddr>) -> Self {
        let mut guard = self.clone();
        for ip in [bound, reached].into_iter().flatten() {
            guard.add_addr(ip);
        }
        guard
    }
}

/// Serving bounds; tests use smaller values.
#[derive(Clone, Copy, Debug)]
pub struct ServeConfig {
    /// Maximum request-body bytes.
    pub body_limit: usize,
    /// Whole-connection deadline.
    pub deadline: Duration,
    /// Maximum HTTP header bytes (hyper read buffer).
    pub header_limit: usize,
    /// Deadline for the 0x16 peek and the TLS handshake.
    pub handshake_timeout: Duration,
    /// Maximum concurrent connections from one client IP.
    pub max_connections_per_ip: usize,
    /// Accept only TLS, even on a loopback listener (the one-port plain-and-TLS
    /// mode is off). A listener that is not on a loopback address is always
    /// TLS-only, whatever this says (IPP-1).
    pub require_tls: bool,
}
impl Default for ServeConfig {
    fn default() -> Self {
        Self {
            body_limit: MAX_BODY,
            deadline: CONNECTION_DEADLINE,
            header_limit: 64 * 1024,
            handshake_timeout: Duration::from_secs(10),
            max_connections_per_ip: 10,
            require_tls: false,
        }
    }
}

/// A validated HTTP route.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Route {
    /// POST /ipp/print or /ipp/print/{queue}: an IPP request.
    Print {
        /// The queue path segment, if the target names one.
        queue: Option<String>,
    },
    /// GET / or /status: the human status page.
    Status,
    /// GET /healthz: the machine health probe.
    Health,
    /// GET /ipp/print[/slug]/icon-{size}.png: a printer icon.
    Icon {
        /// The queue path segment, when present.
        queue: Option<String>,
        /// Requested icon size in pixels.
        size: u16,
    },
}

/// Request-level rejection, mapped to an HTTP status.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HttpError {
    /// Method other than POST.
    MethodNotAllowed,
    /// Unknown resource path.
    NotFound,
    /// Content-Type is not application/ipp.
    UnsupportedMedia,
    /// Body exceeds the configured limit.
    BodyTooLarge,
    /// Malformed target.
    BadRequest,
    /// A browser-originated request or a foreign `Host` (browser guard).
    Forbidden,
}
impl HttpError {
    /// The HTTP status for this rejection.
    pub fn status(self) -> StatusCode {
        match self {
            Self::MethodNotAllowed => StatusCode::METHOD_NOT_ALLOWED,
            Self::NotFound => StatusCode::NOT_FOUND,
            Self::UnsupportedMedia => StatusCode::UNSUPPORTED_MEDIA_TYPE,
            Self::BodyTooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            Self::BadRequest => StatusCode::BAD_REQUEST,
            Self::Forbidden => StatusCode::FORBIDDEN,
        }
    }
}

/// Validate method, path and content type, returning the route.
pub fn route(method: &Method, path: &str, content_type: Option<&str>) -> Result<Route, HttpError> {
    if method == Method::GET {
        if path == "/healthz" {
            return Ok(Route::Health);
        }
        if path == "/" || path == "/status" {
            return Ok(Route::Status);
        }
        if let Some(rest) = path.strip_prefix("/ipp/print/") {
            let (queue, file) = match rest.split_once('/') {
                Some((slug, file)) => (Some(slug.to_string()), file),
                None => (None, rest),
            };
            if let Some(size) = file
                .strip_prefix("icon-")
                .and_then(|file| file.strip_suffix(".png"))
                .and_then(|size| size.parse::<u16>().ok())
            {
                return Ok(Route::Icon { queue, size });
            }
        }
        return Err(HttpError::NotFound);
    }
    if method != Method::POST {
        return Err(HttpError::MethodNotAllowed);
    }
    let queue = match path {
        "/ipp/print" | "/ipp/print/" => None,
        other => Some(
            other
                .strip_prefix("/ipp/print/")
                .ok_or(HttpError::NotFound)?
                .to_string(),
        ),
    };
    if let Some(queue) = &queue
        && (queue.is_empty()
            || queue.len() > 64
            || !queue
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_'))
    {
        return Err(HttpError::BadRequest);
    }
    let ctype = content_type.ok_or(HttpError::UnsupportedMedia)?;
    let ctype = ctype.split(';').next().unwrap_or(ctype).trim();
    if !ctype.eq_ignore_ascii_case("application/ipp") {
        return Err(HttpError::UnsupportedMedia);
    }
    Ok(Route::Print { queue })
}

/// An admitted request: a validated route plus the bounded body.
pub struct Admitted {
    /// Validated route.
    pub route: Route,
    /// Request body bytes (at most the configured limit).
    pub body: Bytes,
    /// Whether the connection is TLS.
    pub secure: bool,
    /// Raw Authorization header, when present.
    pub authorization: Option<String>,
}

/// The pre-body admission decision.
pub enum Admission {
    /// Admit the request with this body limit.
    Allow {
        /// Maximum body bytes to buffer.
        body_limit: usize,
    },
    /// Reject the request without reading its body.
    Deny(Response<Full<Bytes>>),
}

/// Request handler invoked after routing and body admission.
pub trait Handler: Send + Sync + 'static {
    /// Handle one admitted request and return an HTTP response.
    fn handle(&self, request: Admitted) -> Response<Full<Bytes>>;
    /// Decide whether and how much of the body may be read, once the route and
    /// (when available) the IPP operation are known. The default admits the
    /// configured body limit.
    fn pre_admission(
        &self,
        _secure: bool,
        _authorization: Option<&str>,
        _route: &Route,
        _operation: Option<u16>,
        config: &ServeConfig,
    ) -> Admission {
        Admission::Allow {
            body_limit: config.body_limit,
        }
    }
}

/// An early refusal. It says `Connection: close`: the request body may be unread, so
/// the connection is not kept for another request (no request smuggling through an
/// unread body, and a refused client holds no connection slot).
fn error_response(error: HttpError) -> Response<Full<Bytes>> {
    Response::builder()
        .status(error.status())
        .header(header::CONNECTION, "close")
        .body(Full::new(Bytes::new()))
        .expect("static response")
}

async fn handle<H: Handler>(
    handler: Arc<H>,
    config: ServeConfig,
    guard: Arc<ServerGuard>,
    secure: bool,
    request: Request<Incoming>,
) -> Response<Full<Bytes>> {
    // Browser guard: a browser-originated request or a DNS-rebound `Host` is refused first,
    // for every route, before routing and before any of the body is read.
    if !guard.admits(&request) {
        return error_response(HttpError::Forbidden);
    }
    let content_type = request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok());
    let authorization = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let route = match route(request.method(), request.uri().path(), content_type) {
        Ok(route) => route,
        Err(error) => return error_response(error),
    };
    let mut body = request.into_body();
    let mut collected: Vec<u8> = Vec::new();
    // Read only enough to see the IPP operation before authorizing, so an
    // unauthenticated client never gets its document buffered.
    while collected.len() < 4 {
        match body.frame().await {
            Some(Ok(frame)) => {
                if let Ok(data) = frame.into_data() {
                    collected.extend_from_slice(&data);
                }
            }
            Some(Err(_)) => return error_response(HttpError::BadRequest),
            None => break,
        }
    }
    let operation =
        (collected.len() >= 4).then(|| u16::from_be_bytes([collected[2], collected[3]]));
    let admitted_limit =
        match handler.pre_admission(secure, authorization.as_deref(), &route, operation, &config) {
            Admission::Deny(mut response) => {
                // refused before the body is read: close, as for `error_response`
                response.headers_mut().insert(
                    header::CONNECTION,
                    header::HeaderValue::from_static("close"),
                );
                return response;
            }
            Admission::Allow { body_limit } => body_limit,
        };
    if collected.len() > admitted_limit {
        return error_response(HttpError::BodyTooLarge);
    }
    let remaining = admitted_limit - collected.len();
    match Limited::new(body, remaining).collect().await {
        Ok(rest) => collected.extend_from_slice(&rest.to_bytes()),
        Err(_) => return error_response(HttpError::BodyTooLarge),
    }
    handler.handle(Admitted {
        route,
        body: Bytes::from(collected),
        secure,
        authorization,
    })
}

/// Serve one accepted connection, bounded by the configured deadline. Every
/// request passes `guard`'s browser check before it is routed.
pub async fn serve_connection<I, H>(
    stream: I,
    secure: bool,
    config: ServeConfig,
    guard: Arc<ServerGuard>,
    handler: Arc<H>,
) where
    I: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    H: Handler,
{
    let service = service_fn(move |request| {
        let handler = handler.clone();
        let guard = guard.clone();
        async move { Ok::<_, Infallible>(handle(handler, config, guard, secure, request).await) }
    });
    let connection = http1::Builder::new()
        .timer(TokioTimer::new())
        .max_buf_size(config.header_limit.max(8 * 1024))
        .header_read_timeout(config.deadline)
        .serve_connection(TokioIo::new(stream), service);
    let _ = tokio::time::timeout(config.deadline, connection).await;
}

/// Accept loop for the one-port IPPS endpoint.
///
/// On a loopback listener that does not require TLS each connection is sniffed:
/// a TLS ClientHello (first byte 0x16) is accepted by the TLS acceptor when one
/// is configured; anything else is plaintext HTTP/1.1. On any other listener,
/// and wherever [`ServeConfig::require_tls`] is set, plaintext is never served:
/// a connection that is not a TLS ClientHello is closed without a reply
/// (IPP-1). With no TLS configuration, ClientHello connections are
/// dropped.
///
/// The browser guard admits `localhost`, `127.0.0.1`, `[::1]` and the bound
/// address as the `Host`, and the connection budget is [`MAX_CONNECTIONS`] for
/// this listener alone; [`serve_guarded`] shares one guard across listeners.
pub async fn serve<H: Handler>(
    listener: TcpListener,
    tls: Option<Arc<rustls::ServerConfig>>,
    config: ServeConfig,
    handler: Arc<H>,
) -> std::io::Result<()> {
    let guard = ServerGuard::new("localhost", MAX_CONNECTIONS);
    serve_guarded(listener, tls, config, guard, handler).await
}

/// [`serve`] with a guard shared by every listener of one server: its `Host`
/// allow list and its server-wide connection budget.
pub async fn serve_guarded<H: Handler>(
    listener: TcpListener,
    tls: Option<Arc<rustls::ServerConfig>>,
    config: ServeConfig,
    guard: ServerGuard,
    handler: Arc<H>,
) -> std::io::Result<()> {
    // decided once, from the address the listener is really bound to
    let bound = listener.local_addr()?;
    let plaintext_allowed = !config.require_tls && EndpointPolicy::check_bind(bound, false).is_ok();
    let acceptor = tls.map(tokio_rustls::TlsAcceptor::from);
    let per_ip: Arc<Mutex<HashMap<IpAddr, Arc<Semaphore>>>> = Arc::new(Mutex::new(HashMap::new()));
    loop {
        let (stream, peer) = match listener.accept().await {
            Ok(accepted) => accepted,
            Err(_) => {
                // A transient accept failure (EMFILE, interrupted) must not
                // stop the endpoint for everyone.
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            }
        };
        // server-wide first, then per client address; a refused connection is
        // closed without a reply and holds no permit
        let Ok(server_permit) = guard.connections.clone().try_acquire_owned() else {
            drop(stream);
            continue;
        };
        let Some(permit) = acquire_peer(&per_ip, peer.ip(), config.max_connections_per_ip) else {
            drop(stream);
            continue;
        };
        let reached = stream.local_addr().ok().map(|addr| addr.ip());
        let connection_guard = Arc::new(guard.for_connection(Some(bound.ip()), reached));
        let handler = handler.clone();
        let acceptor = acceptor.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let _server_permit = server_permit;
            let guard = connection_guard;
            let mut first = [0u8; 1];
            let peek = tokio::time::timeout(config.handshake_timeout, stream.peek(&mut first));
            match peek.await {
                Ok(Ok(1)) if crate::tls::is_tls_client_hello(first[0]) => {
                    let Some(acceptor) = acceptor else {
                        return;
                    };
                    let accepted =
                        tokio::time::timeout(config.handshake_timeout, acceptor.accept(stream));
                    if let Ok(Ok(tls_stream)) = accepted.await {
                        serve_connection(tls_stream, true, config, guard, handler).await;
                    }
                }
                Ok(Ok(1)) if plaintext_allowed => {
                    serve_connection(stream, false, config, guard, handler).await
                }
                // plaintext on a TLS-only listener: closed without a reply
                _ => {}
            }
        });
    }
}

/// Take a per-IP connection permit, pruning idle per-IP semaphores.
fn acquire_peer(
    map: &Arc<Mutex<HashMap<IpAddr, Arc<Semaphore>>>>,
    ip: IpAddr,
    max: usize,
) -> Option<OwnedSemaphorePermit> {
    let mut map = map.lock().expect("connection map");
    if map.len() > 1024 {
        map.retain(|_, semaphore| Arc::strong_count(semaphore) > 1);
    }
    let semaphore = map
        .entry(ip)
        .or_insert_with(|| Arc::new(Semaphore::new(max)))
        .clone();
    semaphore.try_acquire_owned().ok()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use tokio::net::TcpStream;

    struct Echo;
    impl Handler for Echo {
        fn handle(&self, request: Admitted) -> Response<Full<Bytes>> {
            match request.route {
                Route::Print { queue } => Response::builder()
                    .status(StatusCode::OK)
                    .header("x-queue", queue.unwrap_or_default())
                    .body(Full::new(request.body))
                    .unwrap(),
                Route::Status => Response::builder()
                    .status(StatusCode::OK)
                    .body(Full::new(Bytes::from_static(b"status")))
                    .unwrap(),
                Route::Icon { size, .. } => Response::builder()
                    .status(StatusCode::OK)
                    .header("x-icon-size", size.to_string())
                    .body(Full::new(Bytes::from_static(b"icon")))
                    .unwrap(),
                Route::Health => Response::builder()
                    .status(StatusCode::OK)
                    .body(Full::new(Bytes::from_static(b"health")))
                    .unwrap(),
            }
        }
    }

    #[test]
    fn routes_only_post_application_ipp() {
        assert_eq!(
            route(&Method::POST, "/ipp/print", Some("application/ipp")),
            Ok(Route::Print { queue: None })
        );
        assert_eq!(
            route(
                &Method::POST,
                "/ipp/print/zpl-ql",
                Some("application/ipp; charset=utf-8")
            ),
            Ok(Route::Print {
                queue: Some("zpl-ql".into())
            })
        );
        assert_eq!(route(&Method::GET, "/", None), Ok(Route::Status));
        assert_eq!(
            route(&Method::GET, "/ipp/print/lab/icon-48.png", None),
            Ok(Route::Icon {
                queue: Some("lab".into()),
                size: 48
            })
        );
        assert_eq!(
            route(&Method::GET, "/ipp/print/icon-128.png", None),
            Ok(Route::Icon {
                queue: None,
                size: 128
            })
        );
        assert_eq!(
            route(&Method::GET, "/ipp/print/lab/icon-x.png", None),
            Err(HttpError::NotFound)
        );
        assert_eq!(route(&Method::GET, "/status", None), Ok(Route::Status));
        assert_eq!(route(&Method::GET, "/healthz", None), Ok(Route::Health));
        assert_eq!(
            route(&Method::GET, "/ipp/print", Some("application/ipp")),
            Err(HttpError::NotFound)
        );
        assert_eq!(
            route(&Method::DELETE, "/ipp/print", None),
            Err(HttpError::MethodNotAllowed)
        );
        assert_eq!(
            route(&Method::POST, "/", Some("application/ipp")),
            Err(HttpError::NotFound)
        );
        assert_eq!(
            route(&Method::POST, "/ipp/print", Some("text/plain")),
            Err(HttpError::UnsupportedMedia)
        );
        assert_eq!(
            route(&Method::POST, "/ipp/print", None),
            Err(HttpError::UnsupportedMedia)
        );
        assert_eq!(
            route(&Method::POST, "/ipp/print/Bad", Some("application/ipp")),
            Err(HttpError::BadRequest)
        );
    }

    async fn exchange(request: &str, config: ServeConfig) -> String {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handler = Arc::new(Echo);
        tokio::spawn(async move { serve(listener, None, config, handler).await.unwrap() });
        let mut stream = TcpStream::connect(addr).await.unwrap();
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).await.unwrap();
        String::from_utf8_lossy(&response).into_owned()
    }

    async fn tls_exchange(request: &str) -> String {
        use rustls::pki_types::pem::PemObject as _;
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let dir = crate::tls::private_tempdir();
        let identity = crate::tls::load_or_generate(
            dir.path(),
            "localhost",
            &[std::net::IpAddr::from([127, 0, 0, 1])],
        )
        .unwrap();
        let server_cfg = crate::tls::server_config(&identity).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handler = Arc::new(Echo);
        let config = ServeConfig {
            body_limit: 8,
            deadline: Duration::from_secs(5),
            ..ServeConfig::default()
        };
        tokio::spawn(async move {
            serve(listener, Some(server_cfg), config, handler)
                .await
                .unwrap()
        });

        let mut roots = rustls::RootCertStore::empty();
        let certs: Vec<rustls::pki_types::CertificateDer<'static>> =
            rustls::pki_types::CertificateDer::pem_slice_iter(identity.cert_pem.as_bytes())
                .collect::<Result<_, _>>()
                .unwrap();
        for cert in certs {
            roots.add(cert).unwrap();
        }
        let client = rustls::ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let connector = tokio_rustls::TlsConnector::from(Arc::new(client));
        let name = rustls::pki_types::ServerName::try_from("localhost").unwrap();
        let tcp = TcpStream::connect(addr).await.unwrap();
        let mut stream = connector.connect(name, tcp).await.unwrap();
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).await.unwrap();
        String::from_utf8_lossy(&response).into_owned()
    }

    struct DeniedHandler;
    impl Handler for DeniedHandler {
        fn handle(&self, _request: Admitted) -> Response<Full<Bytes>> {
            Response::builder()
                .status(StatusCode::OK)
                .body(Full::new(Bytes::new()))
                .unwrap()
        }
        fn pre_admission(
            &self,
            _secure: bool,
            _authorization: Option<&str>,
            _route: &Route,
            _operation: Option<u16>,
            _config: &ServeConfig,
        ) -> Admission {
            Admission::Deny(
                Response::builder()
                    .status(StatusCode::UNAUTHORIZED)
                    .body(Full::new(Bytes::new()))
                    .unwrap(),
            )
        }
    }

    struct TinyBodyHandler;
    impl Handler for TinyBodyHandler {
        fn handle(&self, _request: Admitted) -> Response<Full<Bytes>> {
            Response::builder()
                .status(StatusCode::OK)
                .body(Full::new(Bytes::new()))
                .unwrap()
        }
        fn pre_admission(
            &self,
            _secure: bool,
            _authorization: Option<&str>,
            _route: &Route,
            _operation: Option<u16>,
            _config: &ServeConfig,
        ) -> Admission {
            Admission::Allow { body_limit: 16 }
        }
    }

    async fn raw_exchange<H: Handler>(handler: Arc<H>, head: &str) -> String {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let config = ServeConfig::default();
        tokio::spawn(async move {
            let _ = serve(listener, None, config, handler).await;
        });
        let mut stream = TcpStream::connect(addr).await.unwrap();
        stream.write_all(head.as_bytes()).await.unwrap();
        let mut response = Vec::new();
        let read = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            stream.read_to_end(&mut response),
        )
        .await;
        let _ = read;
        String::from_utf8_lossy(&response).into_owned()
    }

    #[tokio::test]
    async fn denied_admission_answers_without_reading_the_body() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        // Content-Length promises a huge body; only the 8-byte IPP header is sent.
        // A handler that denies admission must answer without waiting for a body.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let config = ServeConfig::default();
        let handler = Arc::new(DeniedHandler);
        tokio::spawn(async move {
            let _ = serve(listener, None, config, handler).await;
        });
        let mut stream = TcpStream::connect(addr).await.unwrap();
        stream
            .write_all(
                b"POST /ipp/print HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/ipp\r\nContent-Length: 1048576\r\n\r\n",
            )
            .await
            .unwrap();
        stream
            .write_all(&[2, 0, 0x00, 0x02, 0, 0, 0, 1])
            .await
            .unwrap();
        let mut response = Vec::new();
        let read = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            stream.read_to_end(&mut response),
        )
        .await;
        let _ = read;
        let response = String::from_utf8_lossy(&response);
        assert!(response.starts_with("HTTP/1.1 401"), "{response}");
    }

    #[tokio::test]
    async fn admitted_body_cap_rejects_oversized_bodies() {
        let response = raw_exchange(
            Arc::new(TinyBodyHandler),
            "POST /ipp/print HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/ipp\r\nContent-Length: 100\r\nConnection: close\r\n\r\n0123456789012345678901234567890123456789012345678901234567890123456789012345678901234567890123456789",
        )
        .await;
        assert!(response.starts_with("HTTP/1.1 413"), "{response}");
    }

    #[tokio::test]
    async fn silent_connections_are_timed_out() {
        use tokio::io::AsyncReadExt as _;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handler = Arc::new(Echo);
        let config = ServeConfig {
            body_limit: 8,
            deadline: Duration::from_secs(5),
            handshake_timeout: Duration::from_millis(50),
            ..ServeConfig::default()
        };
        tokio::spawn(async move { serve(listener, None, config, handler).await.unwrap() });
        let mut stream = TcpStream::connect(addr).await.unwrap();
        let mut buffer = [0u8; 1];
        let read = tokio::time::timeout(Duration::from_secs(2), stream.read(&mut buffer)).await;
        assert!(matches!(read, Ok(Ok(0))), "{read:?}");
    }

    #[tokio::test]
    async fn per_ip_connection_admission_is_bounded() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handler = Arc::new(Echo);
        let config = ServeConfig {
            body_limit: 8,
            deadline: Duration::from_secs(30),
            handshake_timeout: Duration::from_secs(30),
            max_connections_per_ip: 1,
            ..ServeConfig::default()
        };
        tokio::spawn(async move { serve(listener, None, config, handler).await.unwrap() });
        let _first = TcpStream::connect(addr).await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        let mut second = TcpStream::connect(addr).await.unwrap();
        second
            .write_all(b"POST /ipp/print HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/ipp\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut buffer = [0u8; 1];
        let read = tokio::time::timeout(Duration::from_secs(2), second.read(&mut buffer)).await;
        assert!(
            matches!(read, Ok(Ok(0)) | Ok(Err(_))),
            "the capped connection must be closed: {read:?}"
        );
    }

    #[tokio::test]
    async fn accepts_tls_after_sniffing() {
        let response = tls_exchange(
            "POST /ipp/print HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/ipp\r\nContent-Length: 2\r\nConnection: close\r\n\r\nhi",
        )
        .await;
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        assert!(response.ends_with("hi"), "{response}");
    }

    #[tokio::test]
    async fn serves_a_bounded_post_and_rejects_bad_requests() {
        let config = ServeConfig {
            body_limit: 8,
            deadline: Duration::from_secs(5),
            ..ServeConfig::default()
        };
        let response = exchange(
            "POST /ipp/print/q1 HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/ipp\r\nContent-Length: 3\r\nConnection: close\r\n\r\nabc",
            config,
        )
        .await;
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        assert!(response.ends_with("abc"));

        let oversized = exchange(
            "POST /ipp/print HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/ipp\r\nContent-Length: 20\r\nConnection: close\r\n\r\n01234567890123456789",
            config,
        )
        .await;
        assert!(oversized.starts_with("HTTP/1.1 413"), "{oversized}");

        let status_page = exchange(
            "GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
            config,
        )
        .await;
        assert!(status_page.starts_with("HTTP/1.1 200"), "{status_page}");
        assert!(status_page.ends_with("status"), "{status_page}");

        let wrong = exchange(
            "GET /ipp/print HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
            config,
        )
        .await;
        assert!(wrong.starts_with("HTTP/1.1 404"), "{wrong}");
    }

    // ---- browser guard ----

    #[test]
    fn host_allow_list_admits_only_this_server() {
        let guard = ServerGuard::new("Printer.Local", MAX_CONNECTIONS)
            .for_connection(Some(IpAddr::from([127, 0, 0, 1])), None);
        for allowed in [
            "localhost",
            "LOCALHOST:8631",
            "127.0.0.1",
            "127.0.0.1:8631",
            "[::1]",
            "[::1]:8631",
            "printer.local",
            "printer.local:631",
        ] {
            assert!(guard.host_allowed(Some(allowed)), "{allowed}");
        }
        for refused in [
            "attacker.example",
            "attacker.example:8631",
            "localhost.attacker.example",
            "127.0.0.1.nip.io:8631",
            "",
            ":8631",
            "localhost:",
            "localhost:http",
            "localhost.",
            "[::1",
            "[::1]x",
            "[::2]:8631",
            "::1",
            "::1:8631",
            "[127.0.0.1]",
            "[localhost]",
            "127.0.0.2",
            "0.0.0.0:8631",
            "[::]:8631",
        ] {
            assert!(!guard.host_allowed(Some(refused)), "{refused:?}");
        }
        assert!(!guard.host_allowed(None), "a missing Host is refused");
        // the bound and reached addresses count; the unspecified address never does
        let lan = ServerGuard::new("localhost", 1).for_connection(
            Some(IpAddr::from([0, 0, 0, 0])),
            Some(IpAddr::from([192, 0, 2, 7])),
        );
        assert!(lan.host_allowed(Some("192.0.2.7:8631")));
        assert!(!lan.host_allowed(Some("0.0.0.0:8631")));
        assert!(!lan.host_allowed(Some("192.0.2.8:8631")));
        // a configured host name that is an address literal is an address
        let literal = ServerGuard::new("[fd00::5]", 1);
        assert!(literal.host_allowed(Some("[fd00::5]:8631")));
        assert!(!literal.host_allowed(Some("fd00::5")));
    }

    /// Send `head` (and nothing else) and return the status line's code. A guarded
    /// refusal must arrive without the body that `Content-Length` promises.
    async fn status_of(head: &str) -> String {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handler = Arc::new(Echo);
        let config = ServeConfig {
            deadline: Duration::from_secs(10),
            ..ServeConfig::default()
        };
        tokio::spawn(async move { serve(listener, None, config, handler).await.unwrap() });
        let head = head.replace("{port}", &addr.port().to_string());
        let mut stream = TcpStream::connect(addr).await.unwrap();
        stream.write_all(head.as_bytes()).await.unwrap();
        let mut response = vec![0u8; 12];
        tokio::time::timeout(Duration::from_secs(3), stream.read_exact(&mut response))
            .await
            .expect("an answer before the promised body")
            .unwrap();
        String::from_utf8_lossy(&response[9..12]).into_owned()
    }

    #[tokio::test]
    async fn refuses_browser_and_rebound_requests_before_the_body() {
        // a body of 1 MiB is promised and never sent: a 403 proves it was not awaited
        let post = |host_and_more: &str| {
            format!(
                "POST /ipp/print HTTP/1.1\r\n{host_and_more}Content-Type: application/ipp\r\nContent-Length: 1048576\r\n\r\n"
            )
        };
        let get = |host_and_more: &str| format!("GET / HTTP/1.1\r\n{host_and_more}\r\n");
        for (what, extra) in [
            ("rebinding Host", "Host: attacker.example:{port}\r\n"),
            ("rebinding Host without port", "Host: attacker.example\r\n"),
            (
                "loopback name inside another",
                "Host: localhost.attacker.example\r\n",
            ),
            ("missing Host", ""),
            (
                "two Host headers",
                "Host: localhost\r\nHost: attacker.example\r\n",
            ),
            ("foreign IPv6 literal", "Host: [::2]:{port}\r\n"),
            (
                "any Origin",
                "Host: localhost:{port}\r\nOrigin: http://localhost:{port}\r\n",
            ),
            ("Origin null", "Host: 127.0.0.1:{port}\r\nOrigin: null\r\n"),
            (
                "cross-site Origin",
                "Host: [::1]:{port}\r\nOrigin: https://attacker.example\r\n",
            ),
        ] {
            assert_eq!(status_of(&post(extra)).await, "403", "POST, {what}");
            assert_eq!(status_of(&get(extra)).await, "403", "GET, {what}");
        }
        // an absolute-form target names the authority the client meant
        assert_eq!(
            status_of(
                "POST http://attacker.example:{port}/ipp/print HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/ipp\r\nContent-Length: 1048576\r\n\r\n"
            )
            .await,
            "403"
        );
        assert_eq!(
            status_of("GET http://attacker.example/healthz HTTP/1.1\r\nHost: localhost\r\n\r\n")
                .await,
            "403"
        );
        // an HTTP/1.0 request without Host is refused as well
        assert_eq!(status_of("GET /healthz HTTP/1.0\r\n\r\n").await, "403");
    }

    #[tokio::test]
    async fn admits_requests_for_this_server() {
        let config = ServeConfig {
            body_limit: 8,
            deadline: Duration::from_secs(5),
            ..ServeConfig::default()
        };
        for host in ["localhost", "127.0.0.1", "LocalHost:1", "[::1]:8631"] {
            let response = exchange(
                &format!("POST /ipp/print HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/ipp\r\nContent-Length: 3\r\nConnection: close\r\n\r\nabc"),
                config,
            )
            .await;
            assert!(response.starts_with("HTTP/1.1 200"), "{host}: {response}");
            assert!(response.ends_with("abc"), "{host}: {response}");
            let health = exchange(
                &format!("GET /healthz HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"),
                config,
            )
            .await;
            assert!(health.starts_with("HTTP/1.1 200"), "{host}: {health}");
        }
        // an absolute-form target for this server is fine
        let absolute = exchange(
            "GET http://127.0.0.1/status HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
            config,
        )
        .await;
        assert!(absolute.starts_with("HTTP/1.1 200"), "{absolute}");
    }

    #[tokio::test]
    async fn the_server_wide_connection_budget_is_shared_by_listeners() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        // one connection for the whole server, two listeners, a generous per-IP cap
        let guard = ServerGuard::new("localhost", 1);
        let config = ServeConfig {
            deadline: Duration::from_secs(30),
            handshake_timeout: Duration::from_secs(30),
            max_connections_per_ip: 10,
            ..ServeConfig::default()
        };
        let mut addrs = Vec::new();
        for _ in 0..2 {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            addrs.push(listener.local_addr().unwrap());
            let guard = guard.clone();
            tokio::spawn(async move {
                serve_guarded(listener, None, config, guard, Arc::new(Echo))
                    .await
                    .unwrap()
            });
        }
        let first = TcpStream::connect(addrs[0]).await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        let request = b"GET /healthz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n";
        let mut second = TcpStream::connect(addrs[1]).await.unwrap();
        second.write_all(request).await.unwrap();
        let mut buffer = [0u8; 1];
        let read = tokio::time::timeout(Duration::from_secs(2), second.read(&mut buffer)).await;
        assert!(
            matches!(read, Ok(Ok(0)) | Ok(Err(_))),
            "over the server-wide budget the connection must be closed: {read:?}"
        );
        // the permit comes back when the first connection ends
        drop(first);
        tokio::time::sleep(Duration::from_millis(100)).await;
        let mut third = TcpStream::connect(addrs[1]).await.unwrap();
        third.write_all(request).await.unwrap();
        let mut response = Vec::new();
        tokio::time::timeout(Duration::from_secs(2), third.read_to_end(&mut response))
            .await
            .unwrap()
            .unwrap();
        assert!(response.starts_with(b"HTTP/1.1 200"), "{response:?}");
    }

    #[tokio::test]
    async fn a_refused_request_closes_the_connection() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        // no `Connection: close` from the client, and a promised body that never comes:
        // the 403 (guard), 404 (route) and 401 (admission) answers each end the connection
        for (handler_denies, head) in [
            (
                false,
                "POST /ipp/print HTTP/1.1\r\nHost: attacker.example\r\nContent-Type: application/ipp\r\nContent-Length: 1048576\r\n\r\n",
            ),
            (false, "GET /nowhere HTTP/1.1\r\nHost: localhost\r\n\r\n"),
            (
                true,
                "POST /ipp/print HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/ipp\r\nContent-Length: 1048576\r\n\r\n\x02\x00\x00\x02\x00\x00\x00\x01",
            ),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let config = ServeConfig {
                deadline: Duration::from_secs(30),
                ..ServeConfig::default()
            };
            if handler_denies {
                tokio::spawn(async move {
                    serve(listener, None, config, Arc::new(DeniedHandler)).await
                });
            } else {
                tokio::spawn(async move { serve(listener, None, config, Arc::new(Echo)).await });
            }
            let mut stream = TcpStream::connect(addr).await.unwrap();
            stream.write_all(head.as_bytes()).await.unwrap();
            let mut response = Vec::new();
            tokio::time::timeout(Duration::from_secs(3), stream.read_to_end(&mut response))
                .await
                .expect("the server must close the connection after a refusal")
                .unwrap();
            let response = String::from_utf8_lossy(&response).to_ascii_lowercase();
            assert!(response.starts_with("http/1.1 4"), "{response}");
            assert!(response.contains("connection: close"), "{response}");
        }
    }

    /// The connection budget across client addresses: on Linux all of 127.0.0.0/8 is loopback, so a
    /// local process can connect from 127.0.0.2; the server-wide budget still counts it.
    /// (macOS configures only 127.0.0.1 on lo0, so this runs on Linux only.)
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn the_server_wide_budget_counts_every_client_address() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        // a listener on 127.0.0.1 accepts a client bound to 127.0.0.2 (Linux loopback)
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let config = ServeConfig {
            deadline: Duration::from_secs(30),
            handshake_timeout: Duration::from_secs(30),
            max_connections_per_ip: 10,
            ..ServeConfig::default()
        };
        let guard = ServerGuard::new("localhost", 1);
        tokio::spawn(async move {
            serve_guarded(listener, None, config, guard, Arc::new(Echo))
                .await
                .unwrap()
        });
        let connect_from = |source: [u8; 4]| async move {
            let socket = tokio::net::TcpSocket::new_v4().unwrap();
            socket
                .bind(std::net::SocketAddr::from((source, 0)))
                .unwrap();
            socket.connect(addr).await.unwrap()
        };
        let _first = connect_from([127, 0, 0, 1]).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        let mut second = connect_from([127, 0, 0, 2]).await;
        second
            .write_all(b"GET /healthz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut buffer = [0u8; 1];
        let read = tokio::time::timeout(Duration::from_secs(2), second.read(&mut buffer)).await;
        assert!(
            matches!(read, Ok(Ok(0)) | Ok(Err(_))),
            "a second client address must not get past the server-wide budget: {read:?}"
        );
    }
}
