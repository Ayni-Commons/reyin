//! Tests of the guarded client against local TLS servers and resolver stubs: no real network.

use std::collections::{HashMap, HashSet, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::sync::Mutex as StdMutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use reyin_flow::{BoxFuture, SecretError, SecretStore, SecretValue, SystemClock};
use rustls::ServerConfig;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;

use super::*;

mod executor;
mod notify;
use crate::egress::UrlBuilder;
use crate::secrets::SecretSet;

// ---- fixtures ----------------------------------------------------------------------------------

struct TestCert {
    der: CertificateDer<'static>,
    key: Vec<u8>,
    pem: String,
}

impl TestCert {
    fn new(names: &[&str]) -> Self {
        let names: Vec<String> = names.iter().map(|n| (*n).to_owned()).collect();
        let params = rcgen::CertificateParams::new(names).unwrap();
        let key = rcgen::KeyPair::generate().unwrap();
        let cert = params.self_signed(&key).unwrap();
        Self {
            der: cert.der().clone(),
            key: key.serialize_der(),
            pem: cert.pem(),
        }
    }

    fn server13(&self) -> Arc<ServerConfig> {
        tls::server_config(
            vec![self.der.clone()],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(self.key.clone())),
        )
        .unwrap()
    }

    fn server12(&self) -> Arc<ServerConfig> {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        Arc::new(
            ServerConfig::builder_with_provider(provider)
                .with_protocol_versions(&[&rustls::version::TLS12])
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(
                    vec![self.der.clone()],
                    PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(self.key.clone())),
                )
                .unwrap(),
        )
    }
}

/// `None` keeps the connection open and silent.
type Handler = Arc<dyn Fn(usize, &str) -> Option<Vec<u8>> + Send + Sync>;

struct Server {
    port: u16,
    accepted: Arc<AtomicUsize>,
    heads: Arc<StdMutex<Vec<String>>>,
    versions: Arc<StdMutex<Vec<rustls::ProtocolVersion>>>,
    task: JoinHandle<()>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Server {
    fn heads(&self) -> Vec<String> {
        self.heads.lock().unwrap().clone()
    }

    fn accepted(&self) -> usize {
        self.accepted.load(Ordering::SeqCst)
    }
}

async fn serve(config: Arc<ServerConfig>, handler: Handler) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let accepted = Arc::new(AtomicUsize::new(0));
    let heads = Arc::new(StdMutex::new(Vec::new()));
    let versions = Arc::new(StdMutex::new(Vec::new()));
    let (a, h, v) = (accepted.clone(), heads.clone(), versions.clone());
    let task = tokio::spawn(async move {
        let acceptor = TlsAcceptor::from(config);
        loop {
            let Ok((tcp, _)) = listener.accept().await else {
                return;
            };
            let index = a.fetch_add(1, Ordering::SeqCst);
            let (acceptor, handler, h, v) =
                (acceptor.clone(), handler.clone(), h.clone(), v.clone());
            tokio::spawn(async move {
                let Ok(mut tls) = acceptor.accept(tcp).await else {
                    return;
                };
                if let Some(version) = tls.get_ref().1.protocol_version() {
                    v.lock().unwrap().push(version);
                }
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                let head_end = loop {
                    let Ok(n) = tls.read(&mut chunk).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break pos + 4;
                    }
                };
                let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
                let wanted = head
                    .lines()
                    .find_map(|l| {
                        l.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                    })
                    .unwrap_or(0);
                while buf.len() < head_end + wanted {
                    let Ok(n) = tls.read(&mut chunk).await else {
                        return;
                    };
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                }
                let text = String::from_utf8_lossy(&buf).to_string();
                h.lock().unwrap().push(text.clone());
                match handler(index, &text) {
                    Some(bytes) => {
                        let _ = tls.write_all(&bytes).await;
                        if bytes.windows(10).any(|w| w == b"X-Stall: 1") {
                            std::future::pending::<()>().await;
                        }
                        let _ = tls.shutdown().await;
                    }
                    None => std::future::pending::<()>().await,
                }
            });
        }
    });
    Server {
        port,
        accepted,
        heads,
        versions,
        task,
    }
}

fn reply(status: &str, headers: &[(&str, &str)], body: &[u8]) -> Vec<u8> {
    let mut out = format!("HTTP/1.1 {status}\r\nConnection: close\r\n");
    for (name, value) in headers {
        out.push_str(&format!("{name}: {value}\r\n"));
    }
    out.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
    let mut bytes = out.into_bytes();
    bytes.extend_from_slice(body);
    bytes
}

fn json_ok() -> Handler {
    Arc::new(|_, _| {
        Some(reply(
            "200 OK",
            &[
                ("Content-Type", "application/json"),
                ("Set-Cookie", "a=b"),
                ("X-Internal", "1"),
            ],
            br#"{"ok":true}"#,
        ))
    })
}

fn path_of(head: &str) -> String {
    head.split_whitespace().nth(1).unwrap_or("").to_owned()
}

fn port_of(head: &str) -> String {
    head.lines()
        .find_map(|l| {
            l.strip_prefix("host: ")
                .or_else(|| l.strip_prefix("Host: "))
        })
        .and_then(|h| h.rsplit_once(':'))
        .map(|(_, p)| p.trim().to_owned())
        .unwrap_or_default()
}

/// Answers per host, one list per resolution; the last list repeats.
#[derive(Default)]
struct StubResolver {
    answers: StdMutex<HashMap<String, VecDeque<Vec<IpAddr>>>>,
    calls: AtomicUsize,
    names: StdMutex<Vec<String>>,
}

impl StubResolver {
    fn set(&self, host: &str, sequence: &[&[&str]]) {
        let list = sequence
            .iter()
            .map(|a| a.iter().map(|t| t.parse().unwrap()).collect())
            .collect();
        self.answers.lock().unwrap().insert(host.to_owned(), list);
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl Resolver for StubResolver {
    fn resolve<'a>(&'a self, host: &'a str) -> BoxFuture<'a, std::io::Result<Vec<IpAddr>>> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.names.lock().unwrap().push(host.to_owned());
            let mut map = self.answers.lock().unwrap();
            let Some(list) = map.get_mut(host) else {
                return Err(std::io::Error::other("no such host"));
            };
            let answer = if list.len() > 1 {
                list.pop_front().unwrap()
            } else {
                list.front().cloned().unwrap_or_default()
            };
            Ok(answer)
        })
    }
}

fn id(name: &str) -> ConnectionId {
    ConnectionId::parse(name).unwrap()
}

fn clock() -> Arc<dyn Clock> {
    Arc::new(SystemClock::new())
}

struct Rig {
    client: GuardedClient,
    server: Server,
    resolver: Arc<StubResolver>,
}

/// A local server for `api.example` (and `b.example`), a resolver stub that maps those names to
/// 127.0.0.1, a connection `shop` allowed to reach them on the server's port and to use the
/// loopback range as an explicit local exception (the test server lives there).
async fn rig(
    handler: Handler,
    tweak: impl FnOnce(&mut ConnectionEgress, &mut EgressPolicy),
) -> Rig {
    rig_with(
        TestCert::new(&["api.example", "b.example"]),
        None,
        handler,
        tweak,
    )
    .await
}

async fn rig_with(
    cert: TestCert,
    server_config: Option<Arc<ServerConfig>>,
    handler: Handler,
    tweak: impl FnOnce(&mut ConnectionEgress, &mut EgressPolicy),
) -> Rig {
    let server = serve(server_config.unwrap_or_else(|| cert.server13()), handler).await;
    let resolver = Arc::new(StubResolver::default());
    resolver.set("api.example", &[&["127.0.0.1"]]);
    resolver.set("b.example", &[&["127.0.0.1"]]);
    let mut conn = ConnectionEgress::new(id("shop"));
    conn.allow = ["api.example", "b.example"]
        .iter()
        .map(|h| {
            AllowEntry::host(h)
                .unwrap()
                .with_ports(&[server.port])
                .unwrap()
        })
        .collect();
    conn.local_exceptions = vec!["127.0.0.0/16".parse().unwrap()];
    let mut policy = EgressPolicy::default();
    tweak(&mut conn, &mut policy);
    policy.connections.push(conn);
    let client =
        GuardedClient::with_test_roots(policy, clock(), resolver.clone(), vec![cert.der]).unwrap();
    Rig {
        client,
        server,
        resolver,
    }
}

fn get(host: &str, port: u16, path: &str) -> Request {
    let url = UrlBuilder::new(host)
        .port(port)
        .path_segment(path)
        .build()
        .unwrap();
    Request::new(Method::GET, url).unwrap()
}

async fn ok_rig() -> Rig {
    rig(json_ok(), |_, _| {}).await
}

// ---- TLS, name and trust (HK-E23, HK-E27) -------------------------------------------------------

#[tokio::test]
async fn pinned_address_validates_hostname_certificate() {
    let r = ok_rig().await;
    let response = r
        .client
        .send(get("api.example", r.server.port, "v1"), &id("shop"))
        .await
        .unwrap();
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(&response.body[..], br#"{"ok":true}"#);
    assert_eq!(response.attempts, 1);
    // One resolution, for the host name; the connection went to the vetted address.
    assert_eq!(r.resolver.calls(), 1);
    assert_eq!(r.resolver.names.lock().unwrap().as_slice(), ["api.example"]);
    // Only the allow-listed headers survive; never cookies.
    assert!(response.headers.contains_key("content-type"));
    assert!(!response.headers.contains_key("set-cookie"));
    assert!(!response.headers.contains_key("x-internal"));
    let head = &r.server.heads()[0];
    assert!(head.starts_with("GET /v1 HTTP/1.1\r\n"), "{head}");
    assert!(
        head.to_ascii_lowercase()
            .contains(&format!("host: api.example:{}\r\n", r.server.port))
    );
    assert!(head.to_ascii_lowercase().contains("connection: close"));
}

#[tokio::test]
async fn tls13_negotiated() {
    let r = ok_rig().await;
    r.client
        .send(get("api.example", r.server.port, "x"), &id("shop"))
        .await
        .unwrap();
    assert_eq!(
        r.server.versions.lock().unwrap().as_slice(),
        [rustls::ProtocolVersion::TLSv1_3]
    );
}

#[tokio::test]
async fn tls12_only_server_refused() {
    let cert = TestCert::new(&["api.example"]);
    let config = cert.server12();
    let r = rig_with(cert, Some(config), json_ok(), |_, _| {}).await;
    let error = r
        .client
        .send(get("api.example", r.server.port, "x"), &id("shop"))
        .await
        .unwrap_err();
    assert_eq!(error, HttpError::Tls);
    // No retry on another version: one connection, no request read.
    assert!(r.server.heads().is_empty());
    assert_eq!(r.resolver.calls(), 1);
}

#[tokio::test]
async fn wrong_name_certificate_refused() {
    // The certificate is trusted, but it is valid for another name.
    let r = rig_with(
        TestCert::new(&["other.example"]),
        None,
        json_ok(),
        |_, _| {},
    )
    .await;
    let error = r
        .client
        .send(get("api.example", r.server.port, "x"), &id("shop"))
        .await
        .unwrap_err();
    assert_eq!(error, HttpError::Tls);
    assert!(r.server.heads().is_empty());
}

#[tokio::test]
async fn user_added_root_not_trusted() {
    // The default client (bundled public roots only) refuses a self-signed server, including
    // when the environment points at the certificate.
    let cert = TestCert::new(&["api.example"]);
    let server = serve(cert.server13(), json_ok()).await;
    let resolver = Arc::new(StubResolver::default());
    resolver.set("api.example", &[&["127.0.0.1"]]);
    let mut conn = ConnectionEgress::new(id("shop"));
    conn.allow = vec![
        AllowEntry::host("api.example")
            .unwrap()
            .with_ports(&[server.port])
            .unwrap(),
    ];
    conn.local_exceptions = vec!["127.0.0.0/16".parse().unwrap()];
    let policy = EgressPolicy {
        connections: vec![conn],
        ..EgressPolicy::default()
    };
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("ca.pem");
    std::fs::write(&file, &cert.pem).unwrap();
    let _guard = ENV_LOCK.lock().await;
    set_env("SSL_CERT_FILE", file.to_str().unwrap());
    set_env("SSL_CERT_DIR", dir.path().to_str().unwrap());
    let client = GuardedClient::with_resolver(policy, clock(), resolver).unwrap();
    let error = client
        .send(get("api.example", server.port, "x"), &id("shop"))
        .await
        .unwrap_err();
    remove_env("SSL_CERT_FILE");
    remove_env("SSL_CERT_DIR");
    assert_eq!(error, HttpError::Tls);
    assert!(server.heads().is_empty());
}

// ---- environment (HK-E11, HK-E21, HK-E28) -------------------------------------------------------

static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[allow(unsafe_code)]
fn set_env(name: &str, value: &str) {
    // SAFETY: tests that touch the environment hold `ENV_LOCK`; nothing else in this test
    // binary reads these variables.
    unsafe { std::env::set_var(name, value) };
}

#[allow(unsafe_code)]
fn remove_env(name: &str) {
    // SAFETY: as `set_env`.
    unsafe { std::env::remove_var(name) };
}

#[tokio::test]
async fn env_proxy_ignored() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(AtomicUsize::new(0));
    let seen2 = seen.clone();
    let task = tokio::spawn(async move {
        while listener.accept().await.is_ok() {
            seen2.fetch_add(1, Ordering::SeqCst);
        }
    });
    let names = [
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "NO_PROXY",
        "http_proxy",
        "https_proxy",
        "all_proxy",
        "no_proxy",
    ];
    let r = ok_rig().await;
    {
        let _guard = ENV_LOCK.lock().await;
        for name in names {
            set_env(name, &proxy);
        }
        let result = r
            .client
            .send(get("api.example", r.server.port, "x"), &id("shop"))
            .await;
        for name in names {
            remove_env(name);
        }
        assert_eq!(result.unwrap().status, StatusCode::OK);
    }
    assert_eq!(
        seen.load(Ordering::SeqCst),
        0,
        "a connection reached the recording proxy"
    );
    assert_eq!(r.server.accepted(), 1);
    task.abort();
}

/// Not a system-proxy test: no seam can report an operating-system proxy to this client,
/// because it reads none. HK-E21 rests on `no_system_proxy_feature` (the dependency closure
/// has no proxy or system-settings reader) plus the hand-run lab item on macOS and Windows.
/// This test only shows the observable result: one resolution for the target host and one
/// connection, to the vetted address.
#[tokio::test]
async fn direct_connection_to_vetted_address_only() {
    let r = ok_rig().await;
    let response = r
        .client
        .send(get("api.example", r.server.port, "x"), &id("shop"))
        .await
        .unwrap();
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(r.resolver.names.lock().unwrap().as_slice(), ["api.example"]);
    assert_eq!(r.server.accepted(), 1);
}

#[test]
fn ssl_cert_env_ignored_and_keylog_off() {
    let _guard = ENV_LOCK.blocking_lock();
    let dir = tempfile::tempdir().unwrap();
    let keylog = dir.path().join("keys.log");
    set_env("SSLKEYLOGFILE", keylog.to_str().unwrap());
    let client = GuardedClient::new(EgressPolicy::default(), clock()).unwrap();
    let config = client.tls_config();
    assert!(!config.key_log.will_log("CLIENT_RANDOM"));
    assert!(!config.key_log.will_log("CLIENT_TRAFFIC_SECRET_0"));
    assert_eq!(config.alpn_protocols, vec![b"http/1.1".to_vec()]);
    remove_env("SSLKEYLOGFILE");
    assert!(!keylog.exists());
}

#[tokio::test]
async fn insecure_env_names_have_no_effect() {
    let cert = TestCert::new(&["other.example"]);
    let r = rig_with(cert, None, json_ok(), |_, _| {}).await;
    let _guard = ENV_LOCK.lock().await;
    for (name, value) in [
        ("NODE_TLS_REJECT_UNAUTHORIZED", "0"),
        ("PYTHONHTTPSVERIFY", "0"),
        ("CURL_CA_BUNDLE", ""),
        ("REYIN_INSECURE", "1"),
    ] {
        set_env(name, value);
    }
    let error = r
        .client
        .send(get("api.example", r.server.port, "x"), &id("shop"))
        .await
        .unwrap_err();
    for name in [
        "NODE_TLS_REJECT_UNAUTHORIZED",
        "PYTHONHTTPSVERIFY",
        "CURL_CA_BUNDLE",
        "REYIN_INSECURE",
    ] {
        remove_env(name);
    }
    assert_eq!(error, HttpError::Tls);
}

/// HK-E12: no way to turn verification off exists in the production source of the client.
#[test]
fn no_insecure_option() {
    for (file, source) in [
        ("client", include_str!("../../client.rs")),
        ("egress", include_str!("../../egress.rs")),
        ("config", include_str!("../../config.rs")),
    ] {
        let production = source.split("#[cfg(test)]").next().unwrap();
        for word in [
            concat!("dang", "erous"),
            concat!("insec", "ure"),
            concat!("NoVer", "ifier"),
            concat!("accept_inv", "alid"),
            concat!("custom_certificate_", "verifier"),
            concat!("danger", "_accept"),
            concat!(".prox", "y("),
            concat!("env::", "var"),
        ] {
            assert!(!production.contains(word), "{file} mentions {word}");
        }
    }
}

/// HK-E21: the dependency closure of this crate has no HTTP stack that reads proxy settings
/// and no platform certificate store.
#[test]
fn no_system_proxy_feature() {
    let lock =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../Cargo.lock")).unwrap();
    let mut deps: HashMap<String, HashSet<String>> = HashMap::new();
    let (mut name, mut in_deps) = (String::new(), false);
    for line in lock.lines() {
        if let Some(n) = line.strip_prefix("name = \"") {
            name = n.trim_end_matches('"').to_owned();
            in_deps = false;
        } else if line.starts_with("dependencies = [") {
            in_deps = true;
        } else if in_deps {
            if line.starts_with(']') {
                in_deps = false;
            } else {
                let dep = line.trim().trim_matches(|c| c == '"' || c == ',');
                let dep = dep.split(' ').next().unwrap_or("");
                deps.entry(name.clone()).or_default().insert(dep.to_owned());
            }
        }
    }
    let mut seen = HashSet::new();
    let mut queue = vec!["reyin-hooks".to_owned()];
    while let Some(next) = queue.pop() {
        if seen.insert(next.clone()) {
            queue.extend(deps.get(&next).into_iter().flatten().cloned());
        }
    }
    assert!(
        seen.contains("hyper") && seen.contains("tokio-rustls"),
        "closure not computed"
    );
    for forbidden in [
        "reqwest",
        "system-configuration",
        "system-configuration-sys",
        "winreg",
        "windows-registry",
        "hyper-proxy",
        "hyper-http-proxy",
        "tokio-socks",
        "hyper-socks2",
        "native-tls",
        "openssl",
        "security-framework",
        "rustls-native-certs",
        "rustls-platform-verifier",
        "hyper-tls",
    ] {
        assert!(
            !seen.contains(forbidden),
            "{forbidden} is in the closure of reyin-hooks"
        );
    }
}

// ---- DNS pinning, rebinding, pooling (HK-E5, HK-E26) ----------------------------------------------

#[tokio::test]
async fn rebinding_reclassified_per_connection() {
    let r = ok_rig().await;
    r.resolver
        .set("api.example", &[&["127.0.0.1"], &["10.0.0.5"]]);
    r.client
        .send(get("api.example", r.server.port, "a"), &id("shop"))
        .await
        .unwrap();
    let error = r
        .client
        .send(get("api.example", r.server.port, "b"), &id("shop"))
        .await
        .unwrap_err();
    assert_eq!(error, HttpError::Policy(PolicyViolation::DeniedAddress));
    assert_eq!(r.server.accepted(), 1);
    assert_eq!(r.resolver.calls(), 2);
}

#[tokio::test]
async fn pool_not_reused_across_address_change() {
    assert_eq!(POOL_MAX_IDLE_PER_HOST, 0);
    let r = ok_rig().await;
    for path in ["a", "b", "c"] {
        r.client
            .send(get("api.example", r.server.port, path), &id("shop"))
            .await
            .unwrap();
    }
    // Every request opened its own connection after its own resolution.
    assert_eq!(r.server.accepted(), 3);
    assert_eq!(r.resolver.calls(), 3);
    for head in r.server.heads() {
        assert!(head.to_ascii_lowercase().contains("connection: close"));
    }
}

#[tokio::test]
async fn mixed_answer_connects_only_to_vetted_address() {
    let r = ok_rig().await;
    r.resolver.set(
        "api.example",
        &[&["10.0.0.5", "169.254.169.254", "127.0.0.1"]],
    );
    // The connection's exception covers 127/8 only, so the private answers are dropped.
    let response = r
        .client
        .send(get("api.example", r.server.port, "x"), &id("shop"))
        .await
        .unwrap();
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(r.server.accepted(), 1);
}

#[tokio::test]
async fn private_answer_without_exception_refused() {
    let r = rig(json_ok(), |c, _| c.local_exceptions.clear()).await;
    let error = r
        .client
        .send(get("api.example", r.server.port, "x"), &id("shop"))
        .await
        .unwrap_err();
    assert_eq!(error, HttpError::Policy(PolicyViolation::DeniedAddress));
    assert_eq!(r.server.accepted(), 0);
    assert_eq!(error.code(), ErrorCode::EEgressDenied);
}

// ---- retry (HK-E13) -------------------------------------------------------------------------------

async fn closed_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    listener.local_addr().unwrap().port()
}

#[tokio::test]
async fn connect_error_single_transparent_retry() {
    let r = ok_rig().await;
    let port = closed_port().await;
    let mut conn = ConnectionEgress::new(id("dead"));
    conn.allow = vec![
        AllowEntry::host("api.example")
            .unwrap()
            .with_ports(&[port])
            .unwrap(),
    ];
    conn.local_exceptions = vec!["127.0.0.0/16".parse().unwrap()];
    let resolver = Arc::new(StubResolver::default());
    resolver.set("api.example", &[&["127.0.0.1"]]);
    let client = GuardedClient::with_test_roots(
        EgressPolicy {
            connections: vec![conn],
            ..EgressPolicy::default()
        },
        clock(),
        resolver.clone(),
        vec![],
    )
    .unwrap();
    let error = client
        .send(get("api.example", port, "x"), &id("dead"))
        .await
        .unwrap_err();
    assert_eq!(error, HttpError::Network(NetKind::Connect));
    assert!(error.retryable());
    assert_eq!(resolver.calls(), 2, "exactly one transparent retry");
    drop(r);
}

#[tokio::test]
async fn each_attempt_rechecks_address() {
    let port = closed_port().await;
    let mut conn = ConnectionEgress::new(id("dead"));
    conn.allow = vec![
        AllowEntry::host("api.example")
            .unwrap()
            .with_ports(&[port])
            .unwrap(),
    ];
    conn.local_exceptions = vec!["127.0.0.0/16".parse().unwrap()];
    let resolver = Arc::new(StubResolver::default());
    resolver.set("api.example", &[&["127.0.0.1"], &["10.0.0.9"]]);
    let client = GuardedClient::with_test_roots(
        EgressPolicy {
            connections: vec![conn],
            ..EgressPolicy::default()
        },
        clock(),
        resolver.clone(),
        vec![],
    )
    .unwrap();
    let error = client
        .send(get("api.example", port, "x"), &id("dead"))
        .await
        .unwrap_err();
    assert_eq!(error, HttpError::Policy(PolicyViolation::DeniedAddress));
    assert_eq!(resolver.calls(), 2);
}

#[tokio::test]
async fn post_without_key_not_built_and_key_sent_once() {
    let r = ok_rig().await;
    let url = UrlBuilder::new("api.example")
        .port(r.server.port)
        .path_segment("orders")
        .build()
        .unwrap();
    let post = Request::new(Method::POST, url.clone())
        .unwrap()
        .body(Bytes::from_static(b"{}"))
        .unwrap();
    assert_eq!(
        r.client.send(post.clone(), &id("shop")).await.unwrap_err(),
        HttpError::Build("idempotency key required")
    );
    assert_eq!(r.server.accepted(), 0);
    let keyed = post.idempotency_key(IdempotencyKey::parse("rf1-abc_123").unwrap());
    r.client.send(keyed, &id("shop")).await.unwrap();
    let head = r.server.heads()[0].to_ascii_lowercase();
    assert_eq!(head.matches("idempotency-key: rf1-abc_123").count(), 1);
    assert!(head.contains("content-type: application/json"));
    assert!(head.contains("content-length: 2"));
}

#[test]
fn idempotency_key_validation() {
    assert!(IdempotencyKey::parse("a").is_ok());
    assert!(IdempotencyKey::parse(&"k".repeat(255)).is_ok());
    for bad in ["", "a b", "a\nb", "a\u{e9}", &"k".repeat(256)] {
        assert!(IdempotencyKey::parse(bad).is_err(), "{bad:?}");
    }
    let engine_key = IdemKey::parse("rf1-0123456789abcdef").expect("engine key grammar");
    assert_eq!(
        IdempotencyKey::from_idem(&engine_key).unwrap().as_str(),
        engine_key.as_str()
    );
}

#[tokio::test]
async fn retry_after_forms() {
    let handler: Handler = Arc::new(|i, _| {
        let future =
            httpdate::fmt_http_date(std::time::SystemTime::now() + Duration::from_secs(30));
        let past =
            httpdate::fmt_http_date(std::time::SystemTime::now() - Duration::from_secs(3600));
        let value = match i {
            0 => "7".to_owned(),
            1 => "99999".to_owned(),
            2 => future,
            3 => past,
            _ => "soon".to_owned(),
        };
        Some(reply(
            "429 Too Many Requests",
            &[("Retry-After", &value)],
            b"",
        ))
    });
    let r = rig(handler, |_, _| {}).await;
    let mut got = Vec::new();
    for _ in 0..5 {
        let response = r
            .client
            .send(get("api.example", r.server.port, "x"), &id("shop"))
            .await
            .unwrap();
        assert!(response.retryable);
        assert_eq!(response.status, StatusCode::TOO_MANY_REQUESTS);
        got.push(response.retry_after);
    }
    assert_eq!(got[0], Some(Duration::from_secs(7)));
    assert_eq!(got[1], Some(MAX_RETRY_AFTER));
    let date = got[2].unwrap();
    assert!(
        date >= Duration::from_secs(25) && date <= Duration::from_secs(30),
        "{date:?}"
    );
    assert_eq!(got[3], Some(Duration::ZERO));
    assert_eq!(got[4], None);
}

#[tokio::test]
async fn error_for_status_and_problem_parse() {
    let long = "x".repeat(900);
    let body = format!(
        r#"{{"type":"https://e/x","title":"{long}","status":503,"detail":"d","instance":"i","extra":1}}"#
    );
    let handler: Handler = Arc::new(move |_, _| {
        Some(reply(
            "503 Service Unavailable",
            &[
                ("Content-Type", "application/problem+json; charset=utf-8"),
                ("Retry-After", "3"),
            ],
            body.as_bytes(),
        ))
    });
    let r = rig(handler, |_, _| {}).await;
    let response = r
        .client
        .send(get("api.example", r.server.port, "x"), &id("shop"))
        .await
        .unwrap();
    let problem = response.problem.clone().unwrap();
    assert_eq!(problem.title.as_ref().unwrap().chars().count(), 512);
    assert_eq!(problem.status, Some(503));
    assert_eq!(problem.detail.as_deref(), Some("d"));
    let error = response.error_for_status().unwrap_err();
    assert!(error.retryable());
    assert_eq!(error.retry_after(), Some(Duration::from_secs(3)));
    assert_eq!(error.code(), ErrorCode::EUpstreamUnavailable);
    let rejected = HttpError::Upstream {
        status: 422,
        problem: None,
        retry_after: None,
    };
    assert!(!rejected.retryable());
    assert_eq!(rejected.code(), ErrorCode::EUpstreamRejected);
    assert_eq!(HttpError::Build("x").code(), ErrorCode::EHookConfig);
    assert!(parse_problem(b"not json").is_none());
    assert!(parse_problem(b"[1]").is_none());
}

// ---- limits (HK-E9, HK-E10, HK-E16) -------------------------------------------------------------------

#[tokio::test]
async fn response_cap_streaming() {
    // No Content-Length: the cap is counted while streaming.
    let handler: Handler = Arc::new(|_, _| {
        let mut out =
            b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/plain\r\n\r\n".to_vec();
        out.extend(std::iter::repeat_n(b'a', (1 << 20) + 1));
        Some(out)
    });
    let r = rig(handler, |_, _| {}).await;
    let error = r
        .client
        .send(get("api.example", r.server.port, "x"), &id("shop"))
        .await
        .unwrap_err();
    assert_eq!(error, HttpError::ResponseTooLarge);
    // A declared length over the cap fails before the body is read.
    let handler: Handler = Arc::new(|_, _| {
        Some(b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/plain\r\nContent-Length: 9999999\r\n\r\nabc".to_vec())
    });
    let r = rig(handler, |_, _| {}).await;
    let error = r
        .client
        .send(get("api.example", r.server.port, "x"), &id("shop"))
        .await
        .unwrap_err();
    assert_eq!(error, HttpError::ResponseTooLarge);
    // Exactly the cap is fine.
    let handler: Handler = Arc::new(|_, _| {
        Some(reply(
            "200 OK",
            &[("Content-Type", "text/plain")],
            &vec![b'a'; 1 << 20],
        ))
    });
    let r = rig(handler, |_, _| {}).await;
    let response = r
        .client
        .send(get("api.example", r.server.port, "x"), &id("shop"))
        .await
        .unwrap();
    assert_eq!(response.body.len(), 1 << 20);
}

#[tokio::test]
async fn request_cap() {
    let r = ok_rig().await;
    let url = UrlBuilder::new("api.example")
        .port(r.server.port)
        .path_segment("x")
        .build()
        .unwrap();
    let big = Request::new(Method::PUT, url.clone())
        .unwrap()
        .body(Bytes::from(vec![0u8; (1 << 20) + 1]))
        .unwrap();
    assert_eq!(
        r.client.send(big, &id("shop")).await.unwrap_err(),
        HttpError::Policy(PolicyViolation::BodyTooLarge)
    );
    assert_eq!(r.server.accepted(), 0);
    assert!(
        Request::new(Method::GET, url)
            .unwrap()
            .body(Bytes::new())
            .is_err()
    );
}

#[tokio::test]
async fn content_type_allowlist() {
    let handler: Handler = Arc::new(|i, _| {
        Some(match i {
            0 => reply("200 OK", &[("Content-Type", "text/html")], b"<b>x</b>"),
            1 => reply("200 OK", &[], b"no type"),
            2 => reply("500 Oops", &[("Content-Type", "text/html")], b"<b>x</b>"),
            _ => reply(
                "200 OK",
                &[("Content-Type", "Text/HTML; charset=utf-8")],
                b"<b>x</b>",
            ),
        })
    });
    let r = rig(handler, |_, _| {}).await;
    let shop = id("shop");
    let send = |req| r.client.send(req, &shop);
    let e = send(get("api.example", r.server.port, "x"))
        .await
        .unwrap_err();
    assert_eq!(e, HttpError::Policy(PolicyViolation::ContentTypeNotAllowed));
    let e = send(get("api.example", r.server.port, "x"))
        .await
        .unwrap_err();
    assert_eq!(e, HttpError::Policy(PolicyViolation::ContentTypeNotAllowed));
    // A failing status keeps its status but not the unaccepted body.
    let response = send(get("api.example", r.server.port, "x")).await.unwrap();
    assert_eq!(response.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(response.body.is_empty());
    // The request can widen the list.
    let widened = get("api.example", r.server.port, "x").accept_content_types(&["text/html"]);
    assert_eq!(send(widened).await.unwrap().body.len(), 8);
}

#[tokio::test]
async fn timeouts_elapse() {
    let r = rig(Arc::new(|_, _| None), |_, _| {}).await;
    let started = std::time::Instant::now();
    let error = r
        .client
        .send(
            get("api.example", r.server.port, "x").timeout(Duration::from_millis(300)),
            &id("shop"),
        )
        .await
        .unwrap_err();
    assert_eq!(error, HttpError::Timeout);
    assert!(error.retryable());
    assert!(started.elapsed() < Duration::from_secs(5));
    // The per-request override is capped.
    let policy = EgressPolicy::default();
    assert_eq!(policy.limits.max_total_timeout, Duration::from_secs(120));
    assert_eq!(policy.limits.connect_timeout, Duration::from_secs(5));
    assert_eq!(policy.limits.total_timeout, Duration::from_secs(30));
    assert_eq!(policy.limits.idle_timeout, Duration::from_secs(15));
}

#[tokio::test]
async fn per_host_bucket() {
    let r = rig(json_ok(), |_, policy| {
        policy.limits.host_burst = 2;
        policy.limits.host_rate = 0.001;
    })
    .await;
    for _ in 0..2 {
        r.client
            .send(get("api.example", r.server.port, "x"), &id("shop"))
            .await
            .unwrap();
    }
    let error = r
        .client
        .send(get("api.example", r.server.port, "x"), &id("shop"))
        .await
        .unwrap_err();
    assert_eq!(error, HttpError::Network(NetKind::RateLimited));
    assert_eq!(r.server.accepted(), 2);
    // Another host has its own bucket.
    r.client
        .send(get("b.example", r.server.port, "x"), &id("shop"))
        .await
        .unwrap();
}

#[tokio::test]
async fn global_inflight_cap() {
    let r = rig(Arc::new(|_, _| None), |_, policy| {
        policy.limits.max_inflight = 2
    })
    .await;
    let mut tasks = Vec::new();
    for _ in 0..4 {
        let (client, port) = (r.client.clone(), r.server.port);
        tasks.push(tokio::spawn(async move {
            client
                .send(
                    get("api.example", port, "x").timeout(Duration::from_millis(600)),
                    &id("shop"),
                )
                .await
        }));
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    // Two are connected and waiting; the other two wait for a slot.
    assert_eq!(r.server.accepted(), 2);
    for task in tasks {
        assert_eq!(task.await.unwrap().unwrap_err(), HttpError::Timeout);
    }
}

// ---- redirects (HK-E8, HK-E22) ------------------------------------------------------------------------

fn redirect_to(location: &str) -> Vec<u8> {
    reply("302 Found", &[("Location", location)], b"")
}

#[tokio::test]
async fn redirects_off() {
    let r = rig(Arc::new(|_, _| Some(redirect_to("/next"))), |_, _| {}).await;
    let error = r
        .client
        .send(get("api.example", r.server.port, "x"), &id("shop"))
        .await
        .unwrap_err();
    assert_eq!(
        error,
        HttpError::Policy(PolicyViolation::RedirectNotAllowed)
    );
    assert_eq!(r.server.accepted(), 1);
}

fn following(c: &mut ConnectionEgress, _: &mut EgressPolicy) {
    c.redirects = RedirectPolicy::Follow { max_hops: 2 };
}

#[tokio::test]
async fn redirect_chain_rechecked() {
    let handler: Handler = Arc::new(|_, head| {
        Some(if path_of(head) == "/next" {
            reply("200 OK", &[("Content-Type", "application/json")], b"{}")
        } else {
            redirect_to("/next")
        })
    });
    let r = rig(handler, following).await;
    let client = r
        .client
        .clone()
        .with_hop_exceptions(vec!["127.0.0.0/16".parse().unwrap()]);
    let response = client
        .send(get("api.example", r.server.port, "x"), &id("shop"))
        .await
        .unwrap();
    assert_eq!(response.status, StatusCode::OK);
    // Each hop resolved again and opened its own connection.
    assert_eq!(r.resolver.calls(), 2);
    assert_eq!(r.server.accepted(), 2);
}

#[tokio::test]
async fn redirect_to_internal_address_refused() {
    // The local exception of the connection never applies to a hop.
    let handler: Handler = Arc::new(|_, _| Some(redirect_to("/next")));
    let r = rig(handler, following).await;
    let error = r
        .client
        .send(get("api.example", r.server.port, "x"), &id("shop"))
        .await
        .unwrap_err();
    assert_eq!(error, HttpError::Policy(PolicyViolation::DeniedAddress));
    assert_eq!(r.server.accepted(), 1);
    // A hop to a literal address, to http, to a userinfo URL or another host is refused.
    for (location, expected) in [
        ("https://127.0.0.1/x", PolicyViolation::IpLiteral),
        ("https://169.254.169.254/x", PolicyViolation::IpLiteral),
        ("https://[::1]/x", PolicyViolation::IpLiteral),
        ("http://api.example/x", PolicyViolation::SchemeNotAllowed),
        ("https://user@api.example/x", PolicyViolation::UserinfoInUrl),
        ("https://evil.example/x", PolicyViolation::HostNotAllowed),
        ("//evil.example/x", PolicyViolation::HostNotAllowed),
        // The URL join normalises the decimal spelling to a canonical literal first.
        ("https://2130706433/", PolicyViolation::IpLiteral),
        // A public literal that the connection lists explicitly is still refused on a hop.
        ("https://8.8.8.8/x", PolicyViolation::IpLiteral),
    ] {
        let location = location.to_owned();
        let shown = location.clone();
        let handler: Handler = Arc::new(move |_, _| Some(redirect_to(&shown)));
        let r = rig(handler, |c, p| {
            following(c, p);
            c.allow.push(AllowEntry::net("8.8.8.0/24".parse().unwrap()));
            c.allow
                .push(AllowEntry::net("127.0.0.0/24".parse().unwrap()));
        })
        .await;
        let client = r
            .client
            .clone()
            .with_hop_exceptions(vec!["127.0.0.0/16".parse().unwrap()]);
        let error = client
            .send(get("api.example", r.server.port, "x"), &id("shop"))
            .await
            .unwrap_err();
        assert_eq!(error, HttpError::Policy(expected), "{location}");
        assert_eq!(
            r.server.accepted(),
            1,
            "no second connection for a refused hop"
        );
    }
}

#[tokio::test]
async fn redirect_rebinding_between_hops_refused() {
    let handler: Handler = Arc::new(|_, head| {
        let port = port_of(head);
        Some(redirect_to(&format!("https://b.example:{port}/x")))
    });
    let r = rig(handler, following).await;
    r.resolver.set("b.example", &[&["10.0.0.7"]]);
    let client = r
        .client
        .clone()
        .with_hop_exceptions(vec!["127.0.0.0/16".parse().unwrap()]);
    let error = client
        .send(get("api.example", r.server.port, "x"), &id("shop"))
        .await
        .unwrap_err();
    assert_eq!(error, HttpError::Policy(PolicyViolation::DeniedAddress));
    assert_eq!(r.server.accepted(), 1);
}

#[tokio::test]
async fn redirect_hop_certificate_validated() {
    // The hop's host is allowed and resolves, but the server certificate is not valid for it.
    let handler: Handler = Arc::new(|_, head| {
        if path_of(head) == "/x" && !head.contains("b.example") {
            Some(redirect_to(&format!(
                "https://b.example:{}/y",
                port_of(head)
            )))
        } else {
            Some(reply(
                "200 OK",
                &[("Content-Type", "application/json")],
                b"{}",
            ))
        }
    });
    let r = rig_with(TestCert::new(&["api.example"]), None, handler, following).await;
    let client = r
        .client
        .clone()
        .with_hop_exceptions(vec!["127.0.0.0/16".parse().unwrap()]);
    let error = client
        .send(get("api.example", r.server.port, "x"), &id("shop"))
        .await
        .unwrap_err();
    assert_eq!(error, HttpError::Tls);
}

#[tokio::test]
async fn too_many_redirects_and_method_rules() {
    let handler: Handler = Arc::new(|_, _| Some(redirect_to("/loop")));
    let r = rig(handler, following).await;
    let client = r
        .client
        .clone()
        .with_hop_exceptions(vec!["127.0.0.0/16".parse().unwrap()]);
    let error = client
        .send(get("api.example", r.server.port, "x"), &id("shop"))
        .await
        .unwrap_err();
    assert_eq!(error, HttpError::Policy(PolicyViolation::TooManyRedirects));
    assert_eq!(r.server.accepted(), 3);
    // 303 turns a POST into a GET without a body; 307 keeps both.
    for (status, method) in [("303 See Other", "GET"), ("307 Temporary Redirect", "POST")] {
        let handler: Handler = Arc::new(move |i, _| {
            Some(if i == 0 {
                reply(status, &[("Location", "/second")], b"")
            } else {
                reply("200 OK", &[("Content-Type", "application/json")], b"{}")
            })
        });
        let r = rig(handler, following).await;
        let client = r
            .client
            .clone()
            .with_hop_exceptions(vec!["127.0.0.0/16".parse().unwrap()]);
        let url = UrlBuilder::new("api.example")
            .port(r.server.port)
            .path_segment("first")
            .build()
            .unwrap();
        let request = Request::new(Method::POST, url)
            .unwrap()
            .body(Bytes::from_static(b"{}"))
            .unwrap()
            .idempotency_key(IdempotencyKey::parse("k1").unwrap());
        client.send(request, &id("shop")).await.unwrap();
        let heads = r.server.heads();
        assert!(
            heads[1].starts_with(&format!("{method} /second")),
            "{status}: {}",
            heads[1]
        );
        assert_eq!(
            heads[1].to_ascii_lowercase().contains("content-length: 2"),
            method == "POST"
        );
    }
}

// ---- headers and credentials (HK-E17, HK-E19) -------------------------------------------------------------

#[test]
fn header_rules() {
    let url = UrlBuilder::new("api.example").build().unwrap();
    let base = || Request::new(Method::GET, url.clone()).unwrap();
    for name in [
        "Host",
        "host",
        "Content-Length",
        "Transfer-Encoding",
        "Connection",
        "Upgrade",
        "TE",
        "Proxy-Authorization",
        "Proxy-Connection",
        "proxy-x",
        "Keep-Alive",
    ] {
        assert_eq!(
            base().header(name, "x").unwrap_err(),
            HttpError::Policy(PolicyViolation::ReservedHeader),
            "{name}"
        );
    }
    assert!(base().header("X-Ok", "value 1").is_ok());
    for bad in ["bad name", "a\r\nb", "", "na\0me", "na:me"] {
        assert!(base().header(bad, "x").is_err(), "{bad:?}");
    }
    for bad in ["a\r\nX: y", "a\nb", "a\0b", "caf\u{e9}", "a\rb"] {
        assert!(base().header("X-A", bad).is_err(), "{bad:?}");
    }
    let mut request = base();
    for n in 0..MAX_REQUEST_HEADERS {
        request = request.header(&format!("x-h{n}"), "v").unwrap();
    }
    assert_eq!(
        request.header("x-more", "v").unwrap_err(),
        HttpError::Build("too many headers")
    );
}

#[test]
fn step_cannot_set_credential_headers() {
    let url = UrlBuilder::new("api.example").build().unwrap();
    for name in [
        "Authorization",
        "authorization",
        "AUTHORIZATION",
        "Proxy-Authorization",
        "Cookie",
    ] {
        assert_eq!(
            Request::new(Method::GET, url.clone())
                .unwrap()
                .header(name, "x")
                .unwrap_err(),
            HttpError::Policy(PolicyViolation::ReservedHeader),
            "{name}"
        );
    }
}

struct FakeStore {
    deny: bool,
}

const TOKEN: &[u8] = b"tok_0123456789abcdefghij";

impl SecretStore for FakeStore {
    fn get<'a>(&'a self, _: &'a SecretRef) -> BoxFuture<'a, Result<SecretValue, SecretError>> {
        Box::pin(async move { SecretValue::from_slice(TOKEN) })
    }
}

impl SecretSetStore for FakeStore {
    fn get_set<'a>(
        &'a self,
        _: &'a SecretRef,
    ) -> BoxFuture<'a, Result<SecretSet, SecretStoreError>> {
        Box::pin(async move {
            if self.deny {
                Err(SecretStoreError::Denied)
            } else {
                SecretSet::new(vec![SecretValue::from_slice(TOKEN).unwrap()])
            }
        })
    }

    fn exists<'a>(&'a self, _: &'a SecretRef) -> BoxFuture<'a, Result<bool, SecretStoreError>> {
        Box::pin(async move { Ok(!self.deny) })
    }
}

fn bearer(deny: bool) -> impl FnOnce(&mut ConnectionEgress, &mut EgressPolicy) {
    move |c, _| {
        c.auth = Some((
            AuthSlot::Header {
                name: http::header::AUTHORIZATION,
                prefix: "Bearer ".into(),
                secret: SecretRef::parse("shop_token").unwrap(),
            },
            Arc::new(FakeStore { deny }),
        ));
    }
}

#[tokio::test]
async fn auth_slot_only_for_own_connection() {
    let r = rig(json_ok(), bearer(false)).await;
    r.client
        .send(get("api.example", r.server.port, "x"), &id("shop"))
        .await
        .unwrap();
    let head = r.server.heads()[0].clone();
    assert!(
        head.to_ascii_lowercase()
            .contains("authorization: bearer tok_0123456789abcdefghij\r\n"),
        "{head}"
    );
}

#[tokio::test]
async fn cross_connection_secret_rejected() {
    let r = rig(json_ok(), bearer(true)).await;
    let error = r
        .client
        .send(get("api.example", r.server.port, "x"), &id("shop"))
        .await
        .unwrap_err();
    assert_eq!(
        error,
        HttpError::Policy(PolicyViolation::CredentialNotOwned)
    );
    assert_eq!(
        r.server.accepted(),
        0,
        "nothing is sent without the credential"
    );
    // The slot's own header cannot also be set by the step.
    let url = UrlBuilder::new("api.example")
        .port(r.server.port)
        .build()
        .unwrap();
    let r = rig(json_ok(), |c, p| {
        c.auth = Some((
            AuthSlot::Header {
                name: HeaderName::from_static("x-api-key"),
                prefix: String::new(),
                secret: SecretRef::parse("shop_token").unwrap(),
            },
            Arc::new(FakeStore { deny: false }),
        ));
        let _ = p;
    })
    .await;
    let request = Request::new(Method::GET, url)
        .unwrap()
        .header("X-Api-Key", "mine")
        .unwrap();
    assert_eq!(
        r.client.send(request, &id("shop")).await.unwrap_err(),
        HttpError::Policy(PolicyViolation::ReservedHeader)
    );
}

#[tokio::test]
async fn basic_and_query_credentials() {
    let r = rig(json_ok(), |c, _| {
        c.auth = Some((
            AuthSlot::Basic {
                user: "shopuser".into(),
                secret: SecretRef::parse("shop_token").unwrap(),
            },
            Arc::new(FakeStore { deny: false }),
        ));
    })
    .await;
    r.client
        .send(get("api.example", r.server.port, "x"), &id("shop"))
        .await
        .unwrap();
    let expected =
        base64::engine::general_purpose::STANDARD.encode(b"shopuser:tok_0123456789abcdefghij");
    assert!(r.server.heads()[0].contains(&format!("Basic {expected}")));

    let r = rig(json_ok(), |c, _| {
        c.auth = Some((
            AuthSlot::Query {
                name: "key".into(),
                secret: SecretRef::parse("shop_token").unwrap(),
            },
            Arc::new(FakeStore { deny: false }),
        ));
    })
    .await;
    let url = UrlBuilder::new("api.example")
        .port(r.server.port)
        .path_segment("x")
        .query_pair("a", "1")
        .build()
        .unwrap();
    r.client
        .send(Request::new(Method::GET, url).unwrap(), &id("shop"))
        .await
        .unwrap();
    assert!(r.server.heads()[0].starts_with("GET /x?a=1&key=tok_0123456789abcdefghij "));
}

// ---- policy, errors and secrets in output ----------------------------------------------------------------

#[tokio::test]
async fn unknown_connection_and_disallowed_destinations() {
    let r = ok_rig().await;
    let (shop, other) = (id("shop"), id("other"));
    let send = |req: Request, conn: ConnectionId| {
        let client = r.client.clone();
        async move { client.send(req, &conn).await }
    };
    assert_eq!(
        send(get("api.example", r.server.port, "x"), other.clone())
            .await
            .unwrap_err(),
        HttpError::Policy(PolicyViolation::HostNotAllowed)
    );
    assert_eq!(
        send(get("evil.example", r.server.port, "x"), shop.clone())
            .await
            .unwrap_err(),
        HttpError::Policy(PolicyViolation::HostNotAllowed)
    );
    assert_eq!(
        send(get("api.example", 8443, "x"), shop.clone())
            .await
            .unwrap_err(),
        HttpError::Policy(PolicyViolation::PortNotAllowed)
    );
    let literal = UrlBuilder::new("127.0.0.1")
        .port(r.server.port)
        .build()
        .unwrap();
    assert_eq!(
        send(Request::new(Method::GET, literal).unwrap(), shop.clone())
            .await
            .unwrap_err(),
        HttpError::Policy(PolicyViolation::IpLiteral)
    );
    assert_eq!(r.server.accepted(), 0);
    assert_eq!(
        r.resolver.calls(),
        0,
        "a refused destination is never resolved"
    );
}

#[test]
fn policy_validation() {
    let mut policy = EgressPolicy::default();
    assert!(policy.validate().is_ok());
    policy.connections = vec![
        ConnectionEgress::new(id("a")),
        ConnectionEgress::new(id("a")),
    ];
    assert!(policy.validate().is_err());
    for tweak in [
        (|l: &mut EgressLimits| l.response_cap = 0) as fn(&mut EgressLimits),
        |l| l.host_rate = f64::NAN,
        |l| l.host_rate = 0.0,
        |l| l.host_burst = 0,
        |l| l.max_inflight = 0,
        |l| l.connect_timeout = Duration::ZERO,
        |l| l.max_total_timeout = Duration::from_secs(121),
        |l| l.total_timeout = Duration::from_secs(200),
    ] {
        let mut policy = EgressPolicy::default();
        tweak(&mut policy.limits);
        assert!(policy.validate().is_err());
        assert!(GuardedClient::new(policy, clock()).is_err());
    }
}

#[tokio::test]
async fn no_secret_or_url_in_errors_or_debug() {
    let canary = "CANARY-9f3a";
    let r = rig(json_ok(), bearer(true)).await;
    let url = UrlBuilder::new("api.example")
        .port(r.server.port)
        .path_segment(canary)
        .query_pair("token", canary)
        .build()
        .unwrap();
    let request = Request::new(Method::GET, url.clone())
        .unwrap()
        .header("X-Custom", canary)
        .unwrap();
    let rendered = format!("{request:?} {url:?}");
    assert!(!rendered.contains(canary), "{rendered}");
    assert!(rendered.contains("api.example"));
    let error = r.client.send(request, &id("shop")).await.unwrap_err();
    let all = format!("{error} {error:?} {:?}", error.clone().into_model());
    assert!(
        !all.contains(canary) && !all.contains("tok_0123") && !all.contains("127.0.0.1"),
        "{all}"
    );
    for violation in [
        PolicyViolation::HostNotAllowed,
        PolicyViolation::DeniedAddress,
        PolicyViolation::InvalidUrl,
    ] {
        let text = HttpError::Policy(violation).to_string();
        assert!(
            !text.contains("127.") && !text.contains("example"),
            "{text}"
        );
    }
    let debug = format!("{:?} {:?}", r.client, ConnectionEgress::new(id("shop")));
    assert!(!debug.contains("tok_"));
    // A denied destination error does not echo the URL either.
    let url = UrlBuilder::new("evil.example")
        .path_segment(canary)
        .build()
        .unwrap();
    let error = r
        .client
        .send(Request::new(Method::GET, url).unwrap(), &id("shop"))
        .await
        .unwrap_err();
    assert!(!format!("{error:?} {error}").contains(canary));
}

#[test]
fn error_model_mapping() {
    let e = HttpError::Policy(PolicyViolation::DeniedAddress).into_model();
    assert_eq!(e.code, ErrorCode::EEgressDenied);
    assert!(!e.retryable);
    let e = HttpError::Timeout.into_model();
    assert_eq!(e.code, ErrorCode::EUpstreamUnavailable);
    assert!(e.retryable);
    assert_eq!(HttpError::Tls.code(), ErrorCode::EUpstreamUnavailable);
    assert!(!HttpError::Tls.retryable());
    assert!(!HttpError::ResponseTooLarge.retryable());
    assert!(HttpError::Network(NetKind::Dns).retryable());
    assert!(!HttpError::Network(NetKind::Protocol).retryable());
    let _ = SocketAddr::from(([127, 0, 0, 1], 1));
}

// ---- credentials across redirects (HK-E8) -------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
enum Form {
    Header,
    Basic,
    Query,
}

fn slot_for(form: Form) -> AuthSlot {
    let secret = SecretRef::parse("shop_token").unwrap();
    match form {
        Form::Header => AuthSlot::Header {
            name: http::header::AUTHORIZATION,
            prefix: "Bearer ".into(),
            secret,
        },
        Form::Basic => AuthSlot::Basic {
            user: "shopuser".into(),
            secret,
        },
        Form::Query => AuthSlot::Query {
            name: "key".into(),
            secret,
        },
    }
}

fn has_credential(form: Form, head: &str) -> bool {
    let head = head.to_ascii_lowercase();
    match form {
        Form::Header => head.contains("authorization: bearer tok_"),
        Form::Basic => head.contains("authorization: basic"),
        Form::Query => head.contains("key=tok_"),
    }
}

/// Redirect scenarios by start path; every other path answers 200.
fn hop_handler() -> Handler {
    Arc::new(|_, head| {
        let port = port_of(head);
        let full = path_of(head);
        let path = full.split('?').next().unwrap_or("");
        let on_b = head.to_ascii_lowercase().contains("host: b.example");
        Some(match path {
            "/ab" => redirect_to(&format!("https://b.example:{port}/end")),
            "/aa" => redirect_to("/end"),
            "/aba" => redirect_to(&format!("https://b.example:{port}/mid")),
            "/mid" if on_b => redirect_to(&format!("https://api.example:{port}/end")),
            _ => reply("200 OK", &[("Content-Type", "application/json")], b"{}"),
        })
    })
}

#[tokio::test]
async fn redirect_strips_credentials() {
    for form in [Form::Header, Form::Basic, Form::Query] {
        for (start, expected) in [
            // (start path, whether each request after the first carries the credential)
            ("ab", vec![false]),
            ("aa", vec![true]),
            ("aba", vec![false, false]),
        ] {
            let r = rig(hop_handler(), |c, p| {
                c.redirects = RedirectPolicy::Follow { max_hops: 3 };
                c.auth = Some((slot_for(form), Arc::new(FakeStore { deny: false })));
                let _ = p;
            })
            .await;
            let client = r
                .client
                .clone()
                .with_hop_exceptions(vec!["127.0.0.0/16".parse().unwrap()]);
            let response = client
                .send(get("api.example", r.server.port, start), &id("shop"))
                .await
                .unwrap();
            assert_eq!(response.status, StatusCode::OK, "{form:?} {start}");
            let heads = r.server.heads();
            assert_eq!(heads.len(), expected.len() + 1, "{form:?} {start}");
            assert!(
                has_credential(form, &heads[0]),
                "{form:?} {start}: first request"
            );
            for (index, keeps) in expected.iter().enumerate() {
                assert_eq!(
                    has_credential(form, &heads[index + 1]),
                    *keeps,
                    "{form:?} {start}: request {}",
                    index + 2
                );
            }
        }
    }
}

// ---- local exceptions (HK-E7), auth validation, buckets, idle timeout ---------------------------------------------

#[tokio::test]
async fn local_exception_scoped() {
    // A wildcard match never reaches a private address, even inside the exception.
    let r = rig(json_ok(), |c, _| {
        c.allow = vec![
            AllowEntry::host("*.api.example")
                .unwrap()
                .with_ports(&[1])
                .unwrap(),
        ];
    })
    .await;
    r.resolver.set("x.api.example", &[&["127.0.0.1"]]);
    let port = 1;
    let error = r
        .client
        .send(get("x.api.example", port, "x"), &id("shop"))
        .await
        .unwrap_err();
    assert_eq!(error, HttpError::Policy(PolicyViolation::DeniedAddress));
    assert_eq!(r.server.accepted(), 0);
    // The same private address through an exact name of the connection is allowed.
    let ok = ok_rig().await;
    ok.client
        .send(get("api.example", ok.server.port, "x"), &id("shop"))
        .await
        .unwrap();
}

#[test]
fn local_exception_width_and_global_space() {
    for ok in [
        "127.0.0.0/16",
        "10.1.2.3/32",
        "192.168.1.0/24",
        "fd00::/48",
        "::1/128",
    ] {
        assert!(
            crate::egress::validate_local_exception(&ok.parse().unwrap()).is_ok(),
            "{ok}"
        );
    }
    for bad in [
        "0.0.0.0/0",
        "::/0",
        "10.0.0.0/8",
        "127.0.0.0/8",
        "8.8.8.8/32",
        "8.8.0.0/16",
        "192.168.0.0/15",
        "fc00::/7",
        "2606:4700::/48",
        "fd00::/47",
    ] {
        assert!(
            crate::egress::validate_local_exception(&bad.parse().unwrap()).is_err(),
            "{bad}"
        );
    }
    let mut conn = ConnectionEgress::new(id("shop"));
    conn.local_exceptions = vec!["0.0.0.0/0".parse().unwrap()];
    let policy = EgressPolicy {
        connections: vec![conn],
        ..EgressPolicy::default()
    };
    assert!(policy.validate().is_err());
    assert!(GuardedClient::new(policy, clock()).is_err());
}

#[test]
fn credential_header_name_validated() {
    for name in [
        "host",
        "content-length",
        "transfer-encoding",
        "connection",
        "upgrade",
        "te",
        "proxy-authorization",
        "proxy-x",
        "cookie",
        "idempotency-key",
    ] {
        let mut conn = ConnectionEgress::new(id("shop"));
        conn.auth = Some((
            AuthSlot::Header {
                name: HeaderName::from_bytes(name.as_bytes()).unwrap(),
                prefix: String::new(),
                secret: SecretRef::parse("shop_token").unwrap(),
            },
            Arc::new(FakeStore { deny: false }),
        ));
        assert!(conn.validate().is_err(), "{name}");
    }
    for slot in [
        AuthSlot::Header {
            name: HeaderName::from_static("x-api-key"),
            prefix: String::new(),
            secret: SecretRef::parse("shop_token").unwrap(),
        },
        slot_for(Form::Header),
        slot_for(Form::Basic),
        slot_for(Form::Query),
    ] {
        let mut conn = ConnectionEgress::new(id("shop"));
        conn.auth = Some((slot, Arc::new(FakeStore { deny: false })));
        assert!(conn.validate().is_ok());
    }
    let mut conn = ConnectionEgress::new(id("shop"));
    conn.auth = Some((
        AuthSlot::Basic {
            user: "a:b".into(),
            secret: SecretRef::parse("shop_token").unwrap(),
        },
        Arc::new(FakeStore { deny: false }),
    ));
    assert!(conn.validate().is_err());
}

#[test]
fn bucket_map_is_bounded_and_not_resettable() {
    let mut policy = EgressPolicy::default();
    policy.limits.host_rate = 0.0001;
    policy.limits.host_burst = 2;
    let client = GuardedClient::new(policy, clock()).unwrap();
    let inner = &client.inner;
    // A busy host: its bucket is used up.
    inner.take_token("busy.example.com").unwrap();
    inner.take_token("busy.example.com").unwrap();
    assert!(inner.take_token("busy.example.com").is_err());
    // Many other names fill the map with partly used (not idle) buckets.
    let mut refused = 0;
    for n in 0..(MAX_BUCKETS + 50) {
        if inner.take_token(&format!("h{n}.example.com")).is_err() {
            refused += 1;
        }
    }
    assert!(
        refused >= 50,
        "the map must fail closed when full ({refused})"
    );
    // The busy host was not reset by the flood.
    assert!(inner.take_token("busy.example.com").is_err());
    assert!(inner.buckets.lock().unwrap().len() <= MAX_BUCKETS);
}

#[tokio::test]
async fn idle_timeout_fires_while_reading_body() {
    // The head arrives, the body never does.
    let handler: Handler = Arc::new(|_, _| {
        Some(
            b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 10\r\nX-Stall: 1\r\n\r\nabc"
                .to_vec(),
        )
    });
    let r = rig(handler, |_, p| {
        p.limits.idle_timeout = Duration::from_millis(300);
    })
    .await;
    let started = std::time::Instant::now();
    let error = r
        .client
        .send(get("api.example", r.server.port, "x"), &id("shop"))
        .await
        .unwrap_err();
    assert_eq!(error, HttpError::Timeout);
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "the idle timer, not the total one"
    );
}
