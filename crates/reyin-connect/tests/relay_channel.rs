//! The relay channel policy (DMN-9, SYN-4b, CH-2, CH-4, CH-6).
//!
//! The relay URL goes through the shared endpoint policy, and the relay
//! session uses the shared TLS 1.3 builder with the bundled public roots. The
//! tests use a fake wss relay with a throwaway certificate; the process
//! environment is set on a child process only, so no `unsafe` is needed.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use common::{Fixture, NOW, local_policy, manager_with_printer};
use rcgen::{CertificateParams, KeyPair, SanType};
use reyin_connect::connector::{ConnectError, Connector, ConnectorConfig, validate_relay_url};
use rustls::ServerConfig;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;

fn url(text: &str) -> url::Url {
    url::Url::parse(text).unwrap()
}

/// DMN-9: `wss` always, `ws` only at a literal loopback address, no user
/// information, the name `localhost` refused.
#[test]
fn relay_url_policy_table() {
    for accepted in [
        "wss://relay.example/connect",
        "wss://relay.example:8443/connect?x=1",
        "wss://127.0.0.1:8443/connect",
        "wss://[::1]:8443/connect",
        "ws://127.0.0.1:9000",
        "ws://127.0.0.2:9000/connect",
        "ws://[::1]:9000",
        // the URL parser normalises numeric spellings to the dotted form, which is loopback
        "ws://127.1:9000",
        "ws://2130706433:9000",
        "ws://0x7f.0.0.1:9000",
    ] {
        assert!(
            validate_relay_url(&url(accepted)).is_ok(),
            "{accepted} must be accepted"
        );
    }
    for refused in [
        // the name localhost is never resolved to decide
        "ws://localhost:9000",
        "ws://LOCALHOST:9000",
        "ws://localhost.:9000",
        "ws://foo.localhost:9000",
        // plaintext to another host
        "ws://relay.example/connect",
        "ws://127.0.0.1.example/connect",
        "ws://10.0.0.1:9000",
        "ws://0.0.0.0:9000",
        "ws://[::]:9000",
        "ws://[::ffff:10.0.0.1]:9000",
        "ws://[fe80::1]:9000",
        // user information, in either scheme
        "ws://user:pw@127.0.0.1:9000",
        "ws://localhost@relay.example/connect",
        "wss://user:pw@relay.example/connect",
        "wss://token@relay.example/connect",
        // other schemes
        "http://127.0.0.1:9000",
        "https://relay.example/connect",
        "ftp://relay.example",
        "wss+tcp://relay.example",
    ] {
        let result = validate_relay_url(&url(refused));
        assert!(result.is_err(), "{refused} must be refused");
    }
}

/// DMN-9: `localhost` by name is refused, also through the connector.
#[tokio::test]
async fn localhost_name_refused() {
    let fixture = Fixture::new();
    let dir = tempfile::tempdir().unwrap();
    for refused in ["ws://localhost:1", "ws://LocalHost:1/connect"] {
        let opened = Connector::open(
            ConnectorConfig {
                relay_url: url(refused),
                root_key: fixture.root.verifying_key(),
                state_dir: dir.path().join("state"),
                policy: local_policy("printer"),
            },
            fixture.connector.clone(),
        )
        .await;
        assert!(
            matches!(opened, Err(ConnectError::Policy(_))),
            "{refused} must be refused by the connector"
        );
    }
}

// ---- a fake wss relay ---------------------------------------------------------------

struct TestCert {
    der: CertificateDer<'static>,
    key: Vec<u8>,
    pem: String,
}

impl TestCert {
    /// A throwaway self-signed certificate for the loopback address.
    fn loopback() -> Self {
        Self::for_ip("127.0.0.1")
    }

    /// A throwaway self-signed certificate for one IP address.
    fn for_ip(ip: &str) -> Self {
        let mut params = CertificateParams::default();
        params.subject_alt_names = vec![SanType::IpAddress(ip.parse().unwrap())];
        params.not_before = rcgen::date_time_ymd(2020, 1, 1);
        params.not_after = rcgen::date_time_ymd(2090, 1, 1);
        let key = KeyPair::generate().unwrap();
        let cert = params.self_signed(&key).unwrap();
        Self {
            der: cert.der().clone(),
            key: key.serialize_der(),
            pem: cert.pem(),
        }
    }

    fn server(&self, versions: &[&'static rustls::SupportedProtocolVersion]) -> Arc<ServerConfig> {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        Arc::new(
            ServerConfig::builder_with_provider(provider)
                .with_protocol_versions(versions)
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

struct Relay {
    address: std::net::SocketAddr,
    /// Connections that completed the TLS handshake and the WebSocket upgrade.
    upgraded: Arc<AtomicUsize>,
}

/// Serve wss on the loopback address; every connection that gets through the
/// handshake is counted and closed.
async fn spawn_relay(config: Arc<ServerConfig>) -> Relay {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let upgraded = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&upgraded);
    let acceptor = TlsAcceptor::from(config);
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let acceptor = acceptor.clone();
            let counter = Arc::clone(&counter);
            tokio::spawn(async move {
                let Ok(tls) = acceptor.accept(stream).await else {
                    return;
                };
                if let Ok(mut socket) = tokio_tungstenite::accept_async(tls).await {
                    counter.fetch_add(1, Ordering::SeqCst);
                    let _ = socket.close(None).await;
                }
            });
        }
    });
    Relay { address, upgraded }
}

// ---- the connector in a child process, with an environment ----------------------------

fn in_child() -> bool {
    std::env::var_os("REYIN_TEST_CHILD").is_some()
}

/// Child: connect once to the relay named by the environment; the result is
/// irrelevant, the parent observes the relay.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn child_relay_connect() {
    if !in_child() {
        return;
    }
    let relay_url = std::env::var("REYIN_TEST_RELAY_URL").unwrap();
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::new();
    let (manager, _device, printer_uid) = manager_with_printer(dir.path()).await;
    let mut connector = Connector::open(
        ConnectorConfig {
            relay_url: url(&relay_url),
            root_key: fixture.root.verifying_key(),
            state_dir: dir.path().join("state"),
            policy: local_policy(&printer_uid),
        },
        fixture.connector.clone(),
    )
    .await
    .unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(20), connector.run_once(&manager, NOW)).await;
    manager.shutdown().await.unwrap();
}

/// Run the child test with `env` set on the child only.
async fn run_child(relay: &Relay, env: Vec<(&'static str, String)>) {
    let relay_url = format!("wss://{}/connect", relay.address);
    let output = tokio::task::spawn_blocking(move || {
        Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "child_relay_connect",
                "--nocapture",
                "--test-threads=1",
            ])
            .env("REYIN_TEST_CHILD", "1")
            .env("REYIN_TEST_RELAY_URL", relay_url)
            .envs(env)
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    assert!(
        output.status.success(),
        "the child failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("1 passed"),
        "the child did not run"
    );
    // let the relay finish counting before the parent reads the counter
    tokio::time::sleep(Duration::from_millis(200)).await;
}

fn write_cert_file(cert: &TestCert) -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("relay-ca.pem");
    std::fs::write(&file, &cert.pem).unwrap();
    let path = file.display().to_string();
    (dir, path)
}

/// CH-6: `SSL_CERT_FILE` and `SSL_CERT_DIR` add no trust for the relay.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ssl_cert_env_ignored() {
    let cert = TestCert::loopback();
    let relay = spawn_relay(cert.server(&[&rustls::version::TLS13])).await;
    let (dir, file) = write_cert_file(&cert);
    run_child(
        &relay,
        vec![
            ("SSL_CERT_FILE", file),
            ("SSL_CERT_DIR", Path::new(dir.path()).display().to_string()),
        ],
    )
    .await;
    assert_eq!(
        relay.upgraded.load(Ordering::SeqCst),
        0,
        "the relay client trusted a certificate that the environment named"
    );
}

// ---- the connector in this process, trusting a private root passed in code ----------

/// Open a connector for `wss://{relay}` and run one session. `roots` is `Some` to trust
/// exactly those certificates (passed in code), or `None` for the default: the bundled
/// public roots.
async fn run_against(relay: &Relay, roots: Option<Vec<Vec<u8>>>) -> Result<(), ConnectError> {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::new();
    let (manager, _device, printer_uid) = manager_with_printer(dir.path()).await;
    let mut connector = Connector::open(
        ConnectorConfig {
            relay_url: url(&format!("wss://{}/connect", relay.address)),
            root_key: fixture.root.verifying_key(),
            state_dir: dir.path().join("state"),
            policy: local_policy(&printer_uid),
        },
        fixture.connector.clone(),
    )
    .await
    .unwrap();
    if let Some(roots) = roots {
        connector.trust_relay_roots(roots).unwrap();
    }
    let result = tokio::time::timeout(Duration::from_secs(20), connector.run_once(&manager, NOW))
        .await
        .expect("the session ended");
    manager.shutdown().await.unwrap();
    result
}

/// Control for the refusals below: a TLS 1.3 relay with a certificate for its
/// name, trusted by the roots passed in code, completes the upgrade.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tls13_relay_negotiated_with_trusted_roots() {
    let cert = TestCert::loopback();
    let relay = spawn_relay(cert.server(&[&rustls::version::TLS13])).await;
    let _ = run_against(&relay, Some(vec![cert.der.as_ref().to_vec()])).await;
    assert_eq!(relay.upgraded.load(Ordering::SeqCst), 1);
}

/// CH-4: a relay that offers only TLS 1.2 is refused, although its
/// certificate is trusted.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tls12_only_relay_refused() {
    let cert = TestCert::loopback();
    let relay = spawn_relay(cert.server(&[&rustls::version::TLS12])).await;
    let result = run_against(&relay, Some(vec![cert.der.as_ref().to_vec()])).await;
    assert!(
        matches!(result, Err(ConnectError::Transport(_))),
        "{result:?}"
    );
    assert_eq!(
        relay.upgraded.load(Ordering::SeqCst),
        0,
        "a TLS 1.2-only relay was accepted"
    );
}

/// CH-5: the name of the URL is verified; a trusted certificate for another
/// address is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn relay_wrong_name_refused() {
    let cert = TestCert::for_ip("10.0.0.1");
    let relay = spawn_relay(cert.server(&[&rustls::version::TLS13])).await;
    let result = run_against(&relay, Some(vec![cert.der.as_ref().to_vec()])).await;
    assert!(result.is_err());
    assert_eq!(relay.upgraded.load(Ordering::SeqCst), 0);
}

/// CH-6: without roots passed in code the bundled public roots decide, and a private
/// certificate is not among them (the default path, not an empty custom store).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn private_certificate_refused_with_the_default_roots() {
    let cert = TestCert::loopback();
    let relay = spawn_relay(cert.server(&[&rustls::version::TLS13])).await;
    let result = run_against(&relay, None).await;
    assert!(
        matches!(result, Err(ConnectError::Transport(_))),
        "{result:?}"
    );
    assert_eq!(relay.upgraded.load(Ordering::SeqCst), 0);
}

/// An empty list or a broken certificate is refused when the roots are set, not at connect
/// time, and leaves the connector on the bundled roots.
#[tokio::test]
async fn trust_relay_roots_validates_its_input() {
    let fixture = Fixture::new();
    let dir = tempfile::tempdir().unwrap();
    let mut connector = Connector::open(
        ConnectorConfig {
            relay_url: url("wss://relay.example/connect"),
            root_key: fixture.root.verifying_key(),
            state_dir: dir.path().join("state"),
            policy: local_policy("printer"),
        },
        fixture.connector.clone(),
    )
    .await
    .unwrap();
    assert!(matches!(
        connector.trust_relay_roots(Vec::new()),
        Err(ConnectError::Policy(_))
    ));
    assert!(matches!(
        connector.trust_relay_roots(vec![vec![1, 2, 3]]),
        Err(ConnectError::Policy(_))
    ));
    connector
        .trust_relay_roots(vec![TestCert::loopback().der.as_ref().to_vec()])
        .unwrap();
}

/// The relay URL text of the daemon flag goes through the same policy, on the
/// text, before it is parsed.
#[test]
fn relay_flag_text_policy() {
    use reyin_connect::connector::parse_relay_url;
    assert_eq!(
        parse_relay_url("ws://127.0.0.1:9000").unwrap().as_str(),
        "ws://127.0.0.1:9000/"
    );
    assert!(parse_relay_url("wss://relay.example/connect").is_ok());
    for refused in [
        "ws://localhost:9000",
        "ws://127.1:9000",
        "ws://2130706433:9000",
        "ws://0x7f.0.0.1:9000",
        "wss://user@relay.example/connect",
        "wss://relay.example/connect#frag",
        "wss://relay.example./connect",
        "ws://relay.example",
        "http://127.0.0.1",
        "relay.example",
    ] {
        let error = parse_relay_url(refused).unwrap_err();
        assert!(error.contains("E_INSECURE_CHANNEL"), "{refused}: {error}");
    }
}
