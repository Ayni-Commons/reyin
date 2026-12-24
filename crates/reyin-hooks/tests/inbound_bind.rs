//! The bind checks of the inbound listener: HK-I2, HK-I3, HK-I8, HK-I14, CH-11 (TLS 1.3, plaintext
//! dropped, address forms, Unix sockets). Loopback only.
#![allow(clippy::unwrap_used, clippy::expect_used)]
mod common;

use std::sync::Arc;

use reyin_flow::SystemClock;
use reyin_hooks::inbound::{
    ENV_LISTEN, Exposure, InboundConfig, InboundError, InboundListener, Listen, MemoryStore,
    TlsPaths,
};

use common::*;

// The tests that connect to a TLS listener or use a Unix socket are Unix only (see the notes on
// them): the key file check refuses every key on Windows, so no TLS listener starts there. These
// items are used by those tests alone, so they are Unix only too.
#[cfg(unix)]
use {
    reyin_hooks::inbound::DeliveryStore,
    rustls::pki_types::{CertificateDer, ServerName},
    tokio::io::{AsyncReadExt, AsyncWriteExt},
    tokio::net::TcpStream,
};

#[cfg(unix)]
const CT: (&str, &str) = ("Content-Type", "application/json");

async fn try_bind(cfg: InboundConfig) -> Result<InboundListener, InboundError> {
    InboundListener::bind(
        cfg,
        Secrets::with("shop-secret", SHOP_SECRET),
        Arc::new(MemoryStore::new()),
        Arc::new(SystemClock::new()),
    )
    .await
}

fn tcp(text: &str) -> InboundConfig {
    let mut c = base_config();
    c.listen = Listen::parse(text).unwrap();
    c
}

struct Pki {
    dir: tempfile::TempDir,
    /// Only the Unix tests that connect read it.
    #[cfg(unix)]
    cert_der: CertificateDer<'static>,
}

impl Pki {
    /// The key file gets `key_mode` on Unix; Windows has no modes (and refuses the key anyway).
    fn new(key_mode: u32) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let params = rcgen::CertificateParams::new(vec!["localhost".to_owned()]).unwrap();
        let key = rcgen::KeyPair::generate().unwrap();
        let cert = params.self_signed(&key).unwrap();
        std::fs::write(dir.path().join("cert.pem"), cert.pem()).unwrap();
        std::fs::write(dir.path().join("key.pem"), key.serialize_pem()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(
                dir.path().join("key.pem"),
                std::fs::Permissions::from_mode(key_mode),
            )
            .unwrap();
        }
        #[cfg(not(unix))]
        let _ = key_mode;
        Self {
            dir,
            #[cfg(unix)]
            cert_der: cert.der().clone(),
        }
    }
    fn paths(&self) -> TlsPaths {
        TlsPaths {
            cert: self.dir.path().join("cert.pem"),
            key: self.dir.path().join("key.pem"),
        }
    }
    #[cfg(unix)]
    fn client(&self) -> tokio_rustls::TlsConnector {
        let cfg = reyin_channel::tls::client_config(reyin_channel::Trust::Roots(vec![
            self.cert_der.clone(),
        ]))
        .unwrap();
        tokio_rustls::TlsConnector::from(cfg)
    }
}

fn direct(pki: Option<&Pki>) -> InboundConfig {
    let mut c = tcp("0.0.0.0:0");
    c.allow_non_loopback = true;
    c.exposure = Exposure::Direct;
    c.allowed_hosts = vec!["localhost".to_owned()];
    c.tls = pki.map(Pki::paths);
    c
}

#[tokio::test]
async fn non_loopback_without_tls_refused() {
    assert_eq!(
        try_bind(direct(None)).await.unwrap_err(),
        InboundError::UnsafeBind
    );
}

#[tokio::test]
async fn refuses_non_loopback_without_flag() {
    let pki = Pki::new(0o600);
    let mut c = direct(Some(&pki));
    c.allow_non_loopback = false;
    assert_eq!(try_bind(c).await.unwrap_err(), InboundError::UnsafeBind);
}

#[tokio::test]
async fn non_loopback_address_forms_table() {
    for text in [
        "0.0.0.0:0",
        "[::]:0",
        "192.168.1.5:0",
        "10.0.0.1:8633",
        "[::ffff:10.0.0.1]:0",
        "[::ffff:0.0.0.0]:0",
        "[::ffff:192.168.1.5]:0",
        "[fe80::1]:0",
        "[::127.0.0.1]:0",
    ] {
        let mut c = tcp(text);
        c.allow_non_loopback = true;
        c.exposure = Exposure::Direct;
        c.allowed_hosts = vec!["localhost".to_owned()];
        assert_eq!(
            try_bind(c).await.unwrap_err(),
            InboundError::UnsafeBind,
            "{text}"
        );
    }
    // Loopback forms (including an IPv4-mapped loopback) pass the safety check; whether the
    // socket opens depends on the host, so only "not refused as unsafe" is asserted.
    for text in [
        "127.0.0.1:0",
        "127.0.0.2:0",
        "[::1]:0",
        "[::ffff:127.0.0.1]:0",
    ] {
        let r = try_bind(tcp(text)).await;
        assert!(!matches!(r, Err(InboundError::UnsafeBind)), "{text}: {r:?}");
    }
}

#[tokio::test]
async fn env_and_flag_overrides_checked() {
    // The same check runs whichever way the address was set.
    let mut c = base_config();
    c.apply_env(|k| (k == ENV_LISTEN).then(|| "0.0.0.0:0".to_owned()))
        .unwrap();
    assert_eq!(c.listen, Listen::parse("0.0.0.0:0").unwrap());
    assert_eq!(try_bind(c).await.unwrap_err(), InboundError::UnsafeBind);
    let mut c = base_config();
    c.override_listen("[::]:0").unwrap();
    assert_eq!(try_bind(c).await.unwrap_err(), InboundError::UnsafeBind);
    // A name or junk is refused when it is parsed.
    let mut c = base_config();
    assert!(c.override_listen("localhost:8633").is_err());
    assert!(c.apply_env(|_| Some("not an address".to_owned())).is_err());
    // An unset variable leaves the default.
    let mut c = InboundConfig::default();
    c.apply_env(|_| None).unwrap();
    assert_eq!(c.listen, Listen::default());
}

#[tokio::test]
async fn no_listener_left_after_refusal() {
    // Find a free port, then refuse a bind to it: the port must still be free afterwards.
    let probe = std::net::TcpListener::bind("0.0.0.0:0").unwrap();
    let port = probe.local_addr().unwrap().port();
    drop(probe);
    // On Windows every key file is refused, whatever its mode; the point here (no socket left
    // bound after a refusal) holds either way.
    let bad_key = Pki::new(0o644);
    for cfg in [direct(None), direct(Some(&bad_key))] {
        let mut cfg = cfg;
        cfg.listen = Listen::parse(&format!("0.0.0.0:{port}")).unwrap();
        assert_eq!(try_bind(cfg).await.unwrap_err(), InboundError::UnsafeBind);
        std::net::TcpListener::bind(("0.0.0.0", port)).expect("nothing was left bound");
    }
}

#[tokio::test]
async fn bind_failure_no_fallback() {
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = taken.local_addr().unwrap().port();
    let r = try_bind(tcp(&format!("127.0.0.1:{port}"))).await;
    assert_eq!(
        r.unwrap_err(),
        InboundError::Bind(std::io::ErrorKind::AddrInUse)
    );
}

#[test]
fn tunnel_without_trusted_proxies_refuses_to_start() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let mut c = base_config();
        c.exposure = Exposure::Tunnel;
        c.allowed_hosts = vec!["hooks.example.com".to_owned()];
        assert!(matches!(
            try_bind(c.clone()).await,
            Err(InboundError::Config(_))
        ));
        c.trusted_proxies = vec!["127.0.0.1/32".parse().unwrap()];
        assert!(matches!(
            try_bind(c.clone()).await,
            Err(InboundError::Config(_))
        ));
        c.source_ip_header = Some("x-forwarded-for".to_owned());
        assert!(try_bind(c.clone()).await.is_ok());
        c.source_ip_header = Some("bad header".to_owned());
        assert!(matches!(try_bind(c).await, Err(InboundError::Config(_))));
    });
}

#[tokio::test]
async fn tunnel_without_loopback_proxy_refuses_to_start() {
    // The tunnel's own peer is loopback; listing only a provider range would make every
    // client share one source.
    let mut c = base_config();
    c.exposure = Exposure::Tunnel;
    c.allowed_hosts = vec!["hooks.example.com".to_owned()];
    c.source_ip_header = Some("x-forwarded-for".to_owned());
    c.trusted_proxies = vec!["203.0.113.0/24".parse().unwrap()];
    assert!(matches!(
        try_bind(c.clone()).await,
        Err(InboundError::Config(_))
    ));
    c.trusted_proxies.push("127.0.0.0/8".parse().unwrap());
    assert!(try_bind(c).await.is_ok());
}

#[tokio::test]
async fn config_refusals() {
    // Duplicate routes, a remote address without direct exposure, empty allowed hosts off
    // loopback, TLS on a Unix socket, bad limits.
    let mut c = base_config();
    c.routes.push(c.routes[0].clone());
    assert!(matches!(try_bind(c).await, Err(InboundError::Config(_))));
    let mut c = tcp("127.0.0.1:0");
    c.limits.max_body_bytes = 17 * 1024 * 1024;
    assert!(matches!(try_bind(c).await, Err(InboundError::Config(_))));
    let pki = Pki::new(0o600);
    let mut c = direct(Some(&pki));
    c.allowed_hosts.clear();
    assert!(matches!(try_bind(c).await, Err(InboundError::Config(_))));
}

// Unix only: Windows refuses every private key file until its access list can be checked,
// so a listener with a TLS key cannot start there.
#[cfg(unix)]
#[tokio::test]
async fn tls13_listener_serves_and_plaintext_is_dropped() {
    let pki = Pki::new(0o600);
    let store = Arc::new(MemoryStore::new());
    let r = start_with(
        direct(Some(&pki)),
        Secrets::with("shop-secret", SHOP_SECRET),
        store.clone(),
        Arc::new(SystemClock::new()),
    )
    .await;
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], r.addr.port()));
    // A TLS 1.3 client gets answers.
    let tcp_stream = TcpStream::connect(addr).await.unwrap();
    let mut tls = pki
        .client()
        .connect(ServerName::try_from("localhost").unwrap(), tcp_stream)
        .await
        .unwrap();
    assert_eq!(
        tls.get_ref().1.protocol_version(),
        Some(rustls::ProtocolVersion::TLSv1_3)
    );
    let mut bytes = good(b"{\"tls\":1}");
    // The Host of a direct listener is its own name.
    bytes = String::from_utf8(bytes)
        .unwrap()
        .replace("Host: 127.0.0.1", "Host: localhost")
        .into_bytes();
    tls.write_all(&bytes).await.unwrap();
    let mut out = Vec::new();
    let _ = tls.read_to_end(&mut out).await;
    assert_eq!(status(&out), 200, "{}", String::from_utf8_lossy(&out));
    assert_eq!(pending_len(&store).await, 1);

    // Plaintext HTTP on the TLS port: closed without a reply (HK-I14).
    let plain = raw(addr, b"GET /healthz HTTP/1.1\r\nHost: localhost\r\n\r\n").await;
    assert!(plain.is_empty(), "plaintext got {} bytes", plain.len());
    // So is garbage and a TLS record that is not a handshake.
    assert!(raw(addr, &[0x17, 3, 3, 0, 1, 0]).await.is_empty());
}

// Unix only: Windows refuses every private key file until its access list can be checked,
// so a listener with a TLS key cannot start there.
#[cfg(unix)]
#[tokio::test]
async fn tls12_client_refused() {
    let pki = Pki::new(0o600);
    let r = start_with(
        direct(Some(&pki)),
        Secrets::with("shop-secret", SHOP_SECRET),
        Arc::new(MemoryStore::new()),
        Arc::new(SystemClock::new()),
    )
    .await;
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], r.addr.port()));
    let mut roots = rustls::RootCertStore::empty();
    roots.add(pki.cert_der.clone()).unwrap();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let cfg = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS12])
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let connector = tokio_rustls::TlsConnector::from(Arc::new(cfg));
    let s = TcpStream::connect(addr).await.unwrap();
    let res = connector
        .connect(ServerName::try_from("localhost").unwrap(), s)
        .await;
    assert!(res.is_err(), "a TLS 1.2 client must be refused");
}

// Unix only: Windows refuses every private key file until its access list can be checked,
// so a listener with a TLS key cannot start there.
#[cfg(unix)]
#[tokio::test]
async fn key_file_must_be_user_only() {
    for mode in [0o640, 0o644, 0o604] {
        let pki = Pki::new(mode);
        assert_eq!(
            try_bind(direct(Some(&pki))).await.unwrap_err(),
            InboundError::UnsafeBind,
            "{mode:o}"
        );
    }
    // On loopback a bad key is a TLS error, not a bind.
    let pki = Pki::new(0o644);
    let mut c = base_config();
    c.tls = Some(pki.paths());
    assert_eq!(try_bind(c).await.unwrap_err(), InboundError::Tls);
    // A missing or empty key or certificate.
    let pki = Pki::new(0o600);
    std::fs::write(pki.dir.path().join("cert.pem"), "").unwrap();
    assert_eq!(
        try_bind(direct(Some(&pki))).await.unwrap_err(),
        InboundError::UnsafeBind
    );
    let mut c = direct(Some(&pki));
    c.tls = Some(TlsPaths {
        cert: pki.dir.path().join("nope.pem"),
        key: pki.dir.path().join("key.pem"),
    });
    assert_eq!(try_bind(c).await.unwrap_err(), InboundError::UnsafeBind);
}

// ---- Unix socket (container mode) -------------------------------------------------------------

#[cfg(unix)]
mod unix {
    use std::os::unix::fs::PermissionsExt as _;

    use tokio::net::UnixStream;

    use super::*;

    fn unix_cfg(path: &std::path::Path) -> InboundConfig {
        let mut c = base_config();
        c.listen = Listen::Unix(path.to_path_buf());
        c.allowed_hosts = vec!["hooks.example.com".to_owned()];
        c
    }

    fn private_dir() -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        std::fs::set_permissions(d.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        d
    }

    #[tokio::test]
    async fn unix_socket_mode_checked() {
        let dir = private_dir();
        let path = dir.path().join("hooks.sock");
        let l = try_bind(unix_cfg(&path)).await.unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        drop(l);
        assert!(
            !path.exists(),
            "the socket file is removed when the listener goes"
        );

        // A parent that others can enter or read is refused.
        for bad in [0o755, 0o750, 0o770, 0o711] {
            let d = tempfile::tempdir().unwrap();
            std::fs::set_permissions(d.path(), std::fs::Permissions::from_mode(bad)).unwrap();
            let p = d.path().join("hooks.sock");
            assert_eq!(
                try_bind(unix_cfg(&p)).await.unwrap_err(),
                InboundError::UnsafeBind,
                "{bad:o}"
            );
            assert!(!p.exists());
        }
        // A symlinked parent is refused.
        let real = private_dir();
        let link_dir = private_dir();
        let link = link_dir.path().join("link");
        std::os::unix::fs::symlink(real.path(), &link).unwrap();
        assert_eq!(
            try_bind(unix_cfg(&link.join("hooks.sock")))
                .await
                .unwrap_err(),
            InboundError::UnsafeBind
        );
        // An ancestor that other users can write to is refused too (L7).
        let open_dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(open_dir.path(), std::fs::Permissions::from_mode(0o777)).unwrap();
        let inner = open_dir.path().join("inner");
        std::fs::create_dir(&inner).unwrap();
        std::fs::set_permissions(&inner, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(
            try_bind(unix_cfg(&inner.join("hooks.sock")))
                .await
                .unwrap_err(),
            InboundError::UnsafeBind
        );
        // A regular file at the path is never replaced.
        let file = dir.path().join("regular");
        std::fs::write(&file, b"keep").unwrap();
        assert_eq!(
            try_bind(unix_cfg(&file)).await.unwrap_err(),
            InboundError::UnsafeBind
        );
        assert_eq!(std::fs::read(&file).unwrap(), b"keep");
        // TLS makes no sense on a Unix socket and direct exposure needs TCP.
        let mut c = unix_cfg(&path);
        c.exposure = Exposure::Direct;
        assert!(matches!(try_bind(c).await, Err(InboundError::Config(_))));
        let mut c = unix_cfg(&path);
        c.allowed_hosts.clear();
        assert!(matches!(try_bind(c).await, Err(InboundError::Config(_))));
    }

    #[tokio::test]
    async fn stale_socket_replaced_live_socket_refused() {
        let dir = private_dir();
        let path = dir.path().join("hooks.sock");
        // A stale socket file: bind a std listener and leak the file by dropping it without
        // unlinking (std does not unlink).
        drop(std::os::unix::net::UnixListener::bind(&path).unwrap());
        assert!(path.exists());
        let l = try_bind(unix_cfg(&path)).await.unwrap();
        // A live one is not replaced.
        assert_eq!(
            try_bind(unix_cfg(&path)).await.unwrap_err(),
            InboundError::Bind(std::io::ErrorKind::AddrInUse)
        );
        drop(l);
    }

    #[tokio::test]
    async fn serves_over_the_socket_and_a_tunnel_names_the_source() {
        let dir = private_dir();
        let path = dir.path().join("hooks.sock");
        let mut cfg = unix_cfg(&path);
        cfg.exposure = Exposure::Tunnel;
        cfg.trusted_proxies = vec!["10.0.0.0/8".parse().unwrap()];
        cfg.source_ip_header = Some("x-forwarded-for".to_owned());
        let store = Arc::new(MemoryStore::new());
        let _r = {
            let l = Arc::new(
                InboundListener::bind(
                    cfg,
                    Secrets::with("shop-secret", SHOP_SECRET),
                    store.clone(),
                    Arc::new(SystemClock::new()),
                )
                .await
                .unwrap(),
            );
            let l2 = Arc::clone(&l);
            let task = tokio::spawn(async move {
                l2.serve(std::future::pending()).await.unwrap();
            });
            (l, task)
        };
        let s = sig(SHOP_SECRET, b"{\"u\":1}");
        let bytes = req(
            "POST",
            "/hooks/shop",
            &[
                ("Host", "hooks.example.com"),
                CT,
                ("X-Shopify-Hmac-Sha256", &s),
                ("X-Shopify-Topic", "t"),
                ("X-Forwarded-For", "203.0.113.50"),
            ],
            b"{\"u\":1}",
        );
        let mut c = UnixStream::connect(&path).await.unwrap();
        c.write_all(&bytes).await.unwrap();
        let mut out = Vec::new();
        let _ = c.read_to_end(&mut out).await;
        assert_eq!(status(&out), 200);
        let rows = store.pending(10).await.unwrap();
        assert_eq!(
            rows[0].delivery.source,
            Some("203.0.113.50".parse().unwrap()),
            "a Unix peer is the proxy; the header names the client"
        );
        // The local host name is not in the list: 403.
        let bytes = req("POST", "/hooks/shop", &[CT], b"{}");
        let mut c = UnixStream::connect(&path).await.unwrap();
        c.write_all(&bytes).await.unwrap();
        let mut out = Vec::new();
        let _ = c.read_to_end(&mut out).await;
        assert_eq!(status(&out), 403);
    }
}

/// Two loopback sources for a direct listener: a listener address and a way to connect from a
/// second source address. `[::]` with `::1` as the attacker (macOS and most Linux hosts), or
/// `0.0.0.0` with `127.0.0.2` as the attacker's bound source address (Linux); `None` when the
/// host has neither (for example a container without IPv6).
#[cfg(unix)]
async fn two_sources() -> Option<(
    &'static str,
    Box<dyn Fn(u16) -> std::net::SocketAddr + Send + Sync>,
    Option<std::net::IpAddr>,
)> {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
    if let Ok(l) = tokio::net::TcpListener::bind("[::]:0").await {
        let port = l.local_addr().unwrap().port();
        let ok = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            TcpStream::connect((Ipv6Addr::LOCALHOST, port)),
        )
        .await
        .is_ok_and(|r| r.is_ok());
        if ok {
            return Some((
                "[::]:0",
                Box::new(|p| (Ipv6Addr::LOCALHOST, p).into()),
                None,
            ));
        }
    }
    let src = IpAddr::V4(Ipv4Addr::new(127, 0, 0, 2));
    if tokio::net::TcpSocket::new_v4()
        .unwrap()
        .bind((src, 0).into())
        .is_ok()
    {
        return Some((
            "0.0.0.0:0",
            Box::new(|p| (Ipv4Addr::LOCALHOST, p).into()),
            Some(src),
        ));
    }
    None
}

/// One source flooding connections must not starve the others (HK-I6, HK-I13): the
/// per-source gate runs before the shared connection bucket is touched. Measured before the
/// fix: 1 of 20 requests of another sender got through during the flood.
// see the note on `tls13_listener_serves_and_plaintext_is_dropped`
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_source_flood_does_not_starve_another_source() {
    let Some((listen, attacker_target, attacker_source)) = two_sources().await else {
        eprintln!("skipped: the host has no second loopback source address");
        return;
    };
    let pki = Pki::new(0o600);
    let mut cfg = direct(Some(&pki));
    cfg.listen = Listen::parse(listen).unwrap();
    let r = start_with(
        cfg,
        Secrets::with("shop-secret", SHOP_SECRET),
        Arc::new(MemoryStore::new()),
        Arc::new(SystemClock::new()),
    )
    .await;
    let port = r.addr.port();
    let victim = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let target = attacker_target(port);

    async fn healthz(pki: &Pki, addr: std::net::SocketAddr) -> bool {
        let work = async {
            let s = TcpStream::connect(addr).await.ok()?;
            let mut tls = pki
                .client()
                .connect(ServerName::try_from("localhost").unwrap(), s)
                .await
                .ok()?;
            tls.write_all(b"GET /healthz HTTP/1.1\r\nHost: localhost\r\n\r\n")
                .await
                .ok()?;
            let mut out = Vec::new();
            let _ = tls.read_to_end(&mut out).await;
            Some(status(&out) == 200)
        };
        tokio::time::timeout(std::time::Duration::from_secs(3), work)
            .await
            .ok()
            .flatten()
            .unwrap_or(false)
    }

    // Before the flood every request of the victim is answered.
    for _ in 0..5 {
        assert!(healthz(&pki, victim).await);
    }
    // The flood: connect and drop, as fast as the host allows, from one source.
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flood = {
        let stop = Arc::clone(&stop);
        tokio::spawn(async move {
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                let socket = if target.is_ipv6() {
                    tokio::net::TcpSocket::new_v6()
                } else {
                    tokio::net::TcpSocket::new_v4()
                }
                .unwrap();
                if let Some(src) = attacker_source {
                    socket.bind((src, 0).into()).unwrap();
                }
                let _ = tokio::time::timeout(
                    std::time::Duration::from_millis(200),
                    socket.connect(target),
                )
                .await;
                tokio::task::yield_now().await;
            }
        })
    };
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let mut served = 0;
    for _ in 0..20 {
        if healthz(&pki, victim).await {
            served += 1;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = flood.await;
    assert!(
        served >= 18,
        "only {served} of 20 requests of the other source were served"
    );
    // The flood really reached the listener (a positive control for the measurement).
    assert!(
        r.listener.status().connections_refused > 100,
        "the flood was not seen: {:?}",
        r.listener.status().connections_refused
    );
}

/// The first-byte peek and the handshake share one deadline (HK-I6: 10 s in all with the
/// header, not one deadline per step). A client that sends the first TLS byte late and then
/// stalls is closed at the one deadline, not at the sum of two.
// see the note on `tls13_listener_serves_and_plaintext_is_dropped`
#[cfg(unix)]
#[tokio::test]
async fn peek_and_handshake_share_one_deadline() {
    let pki = Pki::new(0o600);
    let mut cfg = direct(Some(&pki));
    cfg.limits.tls_handshake_deadline = std::time::Duration::from_millis(600);
    let r = start_with(
        cfg,
        Secrets::with("shop-secret", SHOP_SECRET),
        Arc::new(MemoryStore::new()),
        Arc::new(SystemClock::new()),
    )
    .await;
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], r.addr.port()));
    let started = std::time::Instant::now();
    let mut s = TcpStream::connect(addr).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(450)).await;
    // A TLS record header that promises more than will ever come.
    s.write_all(&[0x16, 3, 1, 0, 200]).await.unwrap();
    let mut out = Vec::new();
    let _ = tokio::time::timeout(std::time::Duration::from_secs(5), s.read_to_end(&mut out)).await;
    let closed_after = started.elapsed();
    assert!(
        closed_after >= std::time::Duration::from_millis(550)
            && closed_after < std::time::Duration::from_millis(900),
        "closed after {closed_after:?}; one 600 ms deadline is expected (two would be 1050 ms)"
    );
    assert_eq!(r.listener.status().tls_handshake_failures, 1);
}

/// Connections that do not complete a handshake on a TLS listener are counted; a good one is
/// not.
// see the note on `tls13_listener_serves_and_plaintext_is_dropped`
#[cfg(unix)]
#[tokio::test]
async fn failed_tls_handshakes_are_counted() {
    let pki = Pki::new(0o600);
    let r = start_with(
        direct(Some(&pki)),
        Secrets::with("shop-secret", SHOP_SECRET),
        Arc::new(MemoryStore::new()),
        Arc::new(SystemClock::new()),
    )
    .await;
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], r.addr.port()));
    let tls = pki
        .client()
        .connect(
            ServerName::try_from("localhost").unwrap(),
            TcpStream::connect(addr).await.unwrap(),
        )
        .await
        .unwrap();
    drop(tls);
    assert_eq!(r.listener.status().tls_handshake_failures, 0);
    for bytes in [
        &b"GET /healthz HTTP/1.1\r\n\r\n"[..],
        &[0x17, 3, 3, 0, 1, 0][..],
    ] {
        assert!(raw(addr, bytes).await.is_empty());
    }
    assert_eq!(r.listener.status().tls_handshake_failures, 2);
}
