//! The listener gate of the daemon (CH-11, DMN-8).
//!
//! One function checks every listener address, whichever way it was set (the
//! configuration file, a `REYIN_*` variable or a flag), and the check runs
//! before any socket is bound. The daemon's older rule (no non-loopback IPP or
//! hub listener for now) stays, and both rules are asserted here.
#![cfg(unix)]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::field_reassign_with_default
)]

use std::path::Path;

use reyind::config::{Config, ConfigError, Overrides, load_with_env};
use reyind::daemon;

fn write_config(dir: &Path, extra: &str) -> std::path::PathBuf {
    let path = dir.join("reyind.toml");
    let text = format!("data_dir = {:?}\n{extra}", dir.display().to_string());
    std::fs::write(&path, text).unwrap();
    path
}

fn load(
    dir: &Path,
    file_extra: &str,
    env: &[(&str, &str)],
    overrides: &Overrides,
) -> Result<Config, ConfigError> {
    let path = write_config(dir, file_extra);
    let env: Vec<(String, String)> = env
        .iter()
        .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
        .collect();
    load_with_env(Some(&path), overrides, &|name| {
        env.iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.clone())
    })
}

fn invalid(result: Result<Config, ConfigError>) -> String {
    match result {
        Ok(_) => panic!("the address was accepted"),
        Err(error) => error.to_string(),
    }
}

/// Every non-loopback form, for IPP and for the hub.
const REFUSED: &[&str] = &[
    "0.0.0.0:8631",
    "[::]:8631",
    "10.0.0.1:8631",
    "192.0.2.1:8631",
    "[::ffff:10.0.0.1]:8631",
    "[::ffff:0.0.0.0]:8631",
    "[fe80::1]:8631",
    "[2001:db8::1]:8631",
    "255.255.255.255:8631",
];

/// Literal loopback forms, and what the policy treats as loopback.
const ACCEPTED: &[&str] = &[
    "127.0.0.1:8631",
    "127.0.0.2:8631",
    "127.255.255.254:8631",
    "[::1]:8631",
    "[::ffff:127.0.0.1]:8631",
];

#[test]
fn non_loopback_address_forms_table() {
    let dir = tempfile::tempdir().unwrap();
    for form in REFUSED {
        let message = invalid(load(
            dir.path(),
            "",
            &[("REYIN_IPP_BIND", form)],
            &Overrides::default(),
        ));
        assert!(message.contains("E_INSECURE_CHANNEL"), "{form}: {message}");
        let message = invalid(load(
            dir.path(),
            "",
            &[("REYIN_HUB_BIND", form)],
            &Overrides::default(),
        ));
        assert!(message.contains("E_INSECURE_CHANNEL"), "{form}: {message}");
    }
    for form in ACCEPTED {
        load(
            dir.path(),
            "",
            &[("REYIN_IPP_BIND", form), ("REYIN_HUB_BIND", form)],
            &Overrides::default(),
        )
        .unwrap_or_else(|error| panic!("{form}: {error}"));
    }
    // one bad entry in a list refuses the whole list
    let message = invalid(load(
        dir.path(),
        "",
        &[("REYIN_IPP_BIND", "127.0.0.1:8631, 0.0.0.0:8632")],
        &Overrides::default(),
    ));
    assert!(message.contains("E_INSECURE_CHANNEL"), "{message}");
}

#[test]
fn env_and_flag_overrides_checked() {
    let dir = tempfile::tempdir().unwrap();

    // the configuration file
    let message = invalid(load(
        dir.path(),
        "[ipp]\nbind = [\"10.0.0.5:631\"]\n",
        &[],
        &Overrides::default(),
    ));
    assert!(message.contains("E_INSECURE_CHANNEL"), "{message}");
    let message = invalid(load(
        dir.path(),
        "[hub]\nenabled = true\nbind = \"0.0.0.0:8640\"\n",
        &[],
        &Overrides::default(),
    ));
    assert!(message.contains("E_INSECURE_CHANNEL"), "{message}");

    // the environment
    invalid(load(
        dir.path(),
        "",
        &[("REYIN_IPP_BIND", "0.0.0.0:631")],
        &Overrides::default(),
    ));
    invalid(load(
        dir.path(),
        "",
        &[("REYIN_HUB_BIND", "[::]:8640")],
        &Overrides::default(),
    ));

    // the flags (applied last, so a flag cannot undo a safe file but also cannot sneak past)
    let flags = Overrides {
        ipp_bind: Some(vec!["0.0.0.0:631".parse().unwrap()]),
        ..Overrides::default()
    };
    invalid(load(dir.path(), "", &[], &flags));
    let flags = Overrides {
        hub_bind: Some("192.0.2.9:8640".parse().unwrap()),
        ..Overrides::default()
    };
    invalid(load(dir.path(), "", &[], &flags));

    // a flag that is loopback replaces an unsafe environment value: only the final value counts
    let flags = Overrides {
        ipp_bind: Some(vec!["127.0.0.1:631".parse().unwrap()]),
        ..Overrides::default()
    };
    load(dir.path(), "", &[("REYIN_IPP_BIND", "0.0.0.0:631")], &flags).unwrap();
}

fn base(dir: &Path) -> Config {
    let mut config = Config::default();
    config.data_dir = dir.to_path_buf();
    config.ipp.bind = vec!["127.0.0.1:0".parse().unwrap()];
    config.ipp.tls.mode = "disabled".into();
    config.hub.enabled = false;
    config.control.socket = Some(dir.join("control.sock"));
    config
}

fn message(error: daemon::DaemonError) -> String {
    error.to_string()
}

#[tokio::test]
async fn non_loopback_without_tls_refused_ipp() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = base(dir.path());
    config.ipp.bind = vec!["0.0.0.0:0".parse().unwrap()];
    // TLS off: the registry code
    let error = daemon::start(&config, true, false)
        .await
        .err()
        .expect("refused");
    assert!(message(error).contains("E_INSECURE_CHANNEL"));
    // TLS configured: the daemon's own rule still refuses (both rules are asserted)
    config.ipp.tls.mode = "self-signed".into();
    let error = daemon::start(&config, true, false)
        .await
        .err()
        .expect("refused");
    let text = message(error);
    assert!(text.contains("not offered"), "{text}");
}

#[tokio::test]
async fn non_loopback_without_tls_refused_hub() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = base(dir.path());
    config.hub.enabled = true;
    config.hub.root_key = Some("00".repeat(32));
    config.hub.bind = Some("0.0.0.0:0".parse().unwrap());
    let error = daemon::start_hub_only(&config)
        .await
        .err()
        .expect("refused");
    assert!(message(error).contains("E_INSECURE_CHANNEL"));
    let error = daemon::start(&config, true, true)
        .await
        .err()
        .expect("refused");
    assert!(message(error).contains("E_INSECURE_CHANNEL"));
}

/// A refusal leaves nothing bound and nothing on disk: the check runs before any bind.
#[tokio::test]
async fn no_listener_left_after_refusal() {
    let dir = tempfile::tempdir().unwrap();
    // a free port for IPP, found now and checked again after the refusal
    let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = probe.local_addr().unwrap().port();
    drop(probe);

    let mut config = base(dir.path());
    config.ipp.bind = vec![format!("127.0.0.1:{port}").parse().unwrap()];
    config.hub.enabled = true;
    config.hub.root_key = Some("00".repeat(32));
    config.hub.bind = Some("0.0.0.0:0".parse().unwrap());
    let error = daemon::start(&config, true, true)
        .await
        .err()
        .expect("refused");
    assert!(message(error).contains("E_INSECURE_CHANNEL"));

    std::net::TcpListener::bind(("127.0.0.1", port)).expect("the IPP port was left bound");
    assert!(
        !dir.path().join("control.sock").exists(),
        "a control socket was left"
    );
    assert!(
        !dir.path().join("control.token").exists(),
        "a token was left"
    );
}

// ---- TLS 1.3 on the webhook listener (HK-I2, HK-I14, CH-11) --------

mod webhook_tls {
    use super::*;
    use std::net::SocketAddr;
    use std::os::unix::fs::PermissionsExt as _;
    use std::sync::Arc;

    use reyind::config::{ConnectionSection, HooksTlsSection};
    use rustls::pki_types::{CertificateDer, ServerName};
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpStream;

    /// A throwaway identity in a temporary folder; the key file has the given mode.
    struct Pki {
        dir: tempfile::TempDir,
        cert_der: CertificateDer<'static>,
    }

    impl Pki {
        fn new(key_mode: u32) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let params = rcgen::CertificateParams::new(vec!["localhost".to_owned()]).unwrap();
            let key = rcgen::KeyPair::generate().unwrap();
            let cert = params.self_signed(&key).unwrap();
            std::fs::write(dir.path().join("cert.pem"), cert.pem()).unwrap();
            std::fs::write(dir.path().join("key.pem"), key.serialize_pem()).unwrap();
            std::fs::set_permissions(
                dir.path().join("key.pem"),
                std::fs::Permissions::from_mode(key_mode),
            )
            .unwrap();
            Self {
                dir,
                cert_der: cert.der().clone(),
            }
        }

        fn section(&self) -> HooksTlsSection {
            HooksTlsSection {
                cert: self.dir.path().join("cert.pem"),
                key: self.dir.path().join("key.pem"),
            }
        }

        fn client(&self) -> tokio_rustls::TlsConnector {
            let cfg = reyin_channel::tls::client_config(reyin_channel::Trust::Roots(vec![
                self.cert_der.clone(),
            ]))
            .unwrap();
            tokio_rustls::TlsConnector::from(cfg)
        }
    }

    /// A daemon configuration with one connection and a direct, non-loopback TLS listener
    /// (`0.0.0.0` with port 0; the tests connect through `127.0.0.1`).
    fn direct(dir: &Path, pki: Option<&Pki>, allow: bool) -> Config {
        let mut config = base(dir);
        config.automation.enabled = true;
        let hooks = &mut config.automation.hooks;
        hooks.listen = "0.0.0.0:0".into();
        hooks.exposure = "direct".into();
        hooks.allow_non_loopback = allow;
        hooks.allowed_hosts = vec!["localhost".to_owned()];
        hooks.tls = pki.map(Pki::section);
        let mut connection = ConnectionSection::default();
        connection.name = "shop".into();
        connection.preset = "shopify".into();
        connection.secret = "file:shop-secret".into();
        config.automation.connections.push(connection);
        config
    }

    fn loopback(addr: SocketAddr) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], addr.port()))
    }

    async fn raw(addr: SocketAddr, bytes: &[u8]) -> Vec<u8> {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        let _ = stream.write_all(bytes).await;
        let mut out = Vec::new();
        let _ = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            stream.read_to_end(&mut out),
        )
        .await;
        out
    }

    async fn refused(config: &Config) -> String {
        daemon::start(config, true, false)
            .await
            .err()
            .expect("the daemon must refuse to start")
            .to_string()
    }

    /// A free loopback port, found now: nothing may be listening on it after a refusal.
    fn free_port() -> u16 {
        let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        probe.local_addr().unwrap().port()
    }

    #[test]
    fn non_loopback_without_tls_refused_at_load() {
        let dir = tempfile::tempdir().unwrap();
        let pki = Pki::new(0o600);
        let tls = format!(
            "[automation.hooks.tls]\ncert = {:?}\nkey = {:?}\n",
            pki.dir.path().join("cert.pem").display().to_string(),
            pki.dir.path().join("key.pem").display().to_string()
        );
        let head = "[automation]\nenabled = true\n[automation.hooks]\nlisten = \"0.0.0.0:8633\"\n\
                    exposure = \"direct\"\nallowed_hosts = [\"hooks.example\"]\n";
        // No TLS: refused, even with the flag.
        let text = format!("{head}allow_non_loopback = true\n");
        let message = invalid(load(dir.path(), &text, &[], &Overrides::default()));
        assert!(message.contains("E_INSECURE_CHANNEL"), "{message}");
        // TLS but not the flag: refused.
        let text = format!("{head}\n{tls}");
        let message = invalid(load(dir.path(), &text, &[], &Overrides::default()));
        assert!(message.contains("allow_non_loopback"), "{message}");
        // Both: accepted (nothing is read or bound by loading).
        let text = format!("{head}allow_non_loopback = true\n{tls}");
        load(dir.path(), &text, &[], &Overrides::default()).unwrap();
    }

    #[tokio::test]
    async fn non_loopback_without_tls_refused_before_bind() {
        let pki = Pki::new(0o600);
        // A configuration built in code skips the loading check but not `Automation::start`,
        // which runs the daemon's configuration gate again before anything is read or bound.
        // (The listener's own bind gate, a second line of defence, is pinned by the
        // `reyin-hooks` tests `inbound_bind::non_loopback_without_tls_refused` and
        // `refuses_non_loopback_without_flag`; its refusal reaches the daemon with the same
        // code, see `key_file_group_readable_refused`.)
        for (with_tls, allow) in [(false, true), (true, false), (false, false)] {
            let dir = tempfile::tempdir().unwrap();
            let mut config = direct(dir.path(), with_tls.then_some(&pki), allow);
            let port = free_port();
            config.automation.hooks.listen = format!("0.0.0.0:{port}");
            let text = refused(&config).await;
            assert!(text.contains("E_INSECURE_CHANNEL"), "{text}");
            // Nothing is left bound or on disk.
            std::net::TcpListener::bind(("0.0.0.0", port)).expect("the port was left bound");
            assert!(!dir.path().join("control.sock").exists());
        }
        // The positive control: the same configuration with both keys starts.
        let dir = tempfile::tempdir().unwrap();
        let running = daemon::start(&direct(dir.path(), Some(&pki), true), true, false)
            .await
            .unwrap();
        assert!(running.automation().unwrap().hooks_addr().is_some());
        running.shutdown().await;
    }

    #[tokio::test]
    async fn key_file_group_readable_refused() {
        for mode in [0o640, 0o604, 0o644, 0o660] {
            let pki = Pki::new(mode);
            let dir = tempfile::tempdir().unwrap();
            let config = direct(dir.path(), Some(&pki), true);
            let text = refused(&config).await;
            // The refusal comes from the listener's own bind and carries the registry code.
            assert!(
                text.contains("E_INSECURE_CHANNEL") && text.contains("listener"),
                "{mode:o}: {text}"
            );
            // The error says nothing of the key or its path.
            assert!(!text.contains("key.pem"), "{text}");
        }
        // The same identity with an owner-only key starts (positive control).
        let pki = Pki::new(0o400);
        let dir = tempfile::tempdir().unwrap();
        daemon::start(&direct(dir.path(), Some(&pki), true), true, false)
            .await
            .unwrap()
            .shutdown()
            .await;
    }

    /// Every way the identity can be unusable stops the start (fail closed), and nothing is
    /// left bound or on disk.
    #[tokio::test]
    async fn unusable_identity_stops_the_start() {
        let other = Pki::new(0o600);
        let other_key = std::fs::read(other.dir.path().join("key.pem")).unwrap();
        type Break = fn(&Path, &[u8]);
        let cases: [(&str, Break); 7] = [
            ("missing certificate", |d, _| {
                std::fs::remove_file(d.join("cert.pem")).unwrap();
            }),
            ("empty certificate", |d, _| {
                std::fs::write(d.join("cert.pem"), b"").unwrap();
            }),
            ("garbage key", |d, _| {
                std::fs::write(d.join("key.pem"), b"not a key").unwrap();
            }),
            ("key of another certificate", |d, other_key| {
                std::fs::write(d.join("key.pem"), other_key).unwrap();
            }),
            ("expired certificate", |d, _| {
                let key =
                    rcgen::KeyPair::from_pem(&std::fs::read_to_string(d.join("key.pem")).unwrap())
                        .unwrap();
                let mut params =
                    rcgen::CertificateParams::new(vec!["localhost".to_owned()]).unwrap();
                params.not_before = rcgen::date_time_ymd(2001, 1, 1);
                params.not_after = rcgen::date_time_ymd(2002, 2, 3);
                std::fs::write(d.join("cert.pem"), params.self_signed(&key).unwrap().pem())
                    .unwrap();
            }),
            ("key is a FIFO", |d, _| {
                std::fs::remove_file(d.join("key.pem")).unwrap();
                let made = std::process::Command::new("mkfifo")
                    .arg(d.join("key.pem"))
                    .status();
                assert!(made.is_ok_and(|s| s.success()));
            }),
            ("key is a directory", |d, _| {
                std::fs::remove_file(d.join("key.pem")).unwrap();
                std::fs::create_dir(d.join("key.pem")).unwrap();
            }),
        ];
        for (name, break_it) in cases {
            let pki = Pki::new(0o600);
            break_it(pki.dir.path(), &other_key);
            // The rewritten key keeps the owner-only mode, so the mode is not the reason.
            let key = pki.dir.path().join("key.pem");
            if key.is_file() {
                std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
            }
            let dir = tempfile::tempdir().unwrap();
            let text = refused(&direct(dir.path(), Some(&pki), true)).await;
            assert!(text.contains("listener"), "{name}: {text}");
            assert!(!dir.path().join("control.sock").exists(), "{name}");
        }
        // The positive control: the unbroken identity starts.
        let pki = Pki::new(0o600);
        let dir = tempfile::tempdir().unwrap();
        daemon::start(&direct(dir.path(), Some(&pki), true), true, false)
            .await
            .unwrap()
            .shutdown()
            .await;
    }

    #[tokio::test]
    async fn tls12_client_refused() {
        let pki = Pki::new(0o600);
        let dir = tempfile::tempdir().unwrap();
        let running = daemon::start(&direct(dir.path(), Some(&pki), true), true, false)
            .await
            .unwrap();
        let addr = loopback(running.automation().unwrap().hooks_addr().unwrap());
        // A TLS 1.3 client completes the handshake (positive control).
        let tls = pki
            .client()
            .connect(
                ServerName::try_from("localhost").unwrap(),
                TcpStream::connect(addr).await.unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            tls.get_ref().1.protocol_version(),
            Some(rustls::ProtocolVersion::TLSv1_3)
        );
        // A TLS 1.2-only client is refused: a hand-written TLS 1.2 ClientHello (no
        // `supported_versions`; the ECDSA suite the throwaway certificate fits, with the groups
        // and signature algorithms it needs) gets no ServerHello, only an alert or a close. A
        // server that allowed TLS 1.2 would answer it with a ServerHello (checked as a mutant).
        // The test build has no TLS 1.2 stack and must not get one.
        let mut hello = vec![0x03, 0x03];
        hello.extend_from_slice(&[7u8; 32]); // random
        hello.push(0); // session id
        hello.extend_from_slice(&[0x00, 0x02, 0xc0, 0x2b]); // TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256
        hello.extend_from_slice(&[0x01, 0x00]); // compression: null
        hello.extend_from_slice(&[0x00, 0x10]); // extensions, 16 bytes
        hello.extend_from_slice(&[0x00, 0x0a, 0x00, 0x04, 0x00, 0x02, 0x00, 0x17]); // groups: P-256
        hello.extend_from_slice(&[0x00, 0x0d, 0x00, 0x04, 0x00, 0x02, 0x04, 0x03]); // ecdsa_p256_sha256
        let mut handshake = vec![0x01, 0x00, 0x00, hello.len() as u8];
        handshake.extend_from_slice(&hello);
        let mut record = vec![0x16, 0x03, 0x01, 0x00, handshake.len() as u8];
        record.extend_from_slice(&handshake);
        let reply = raw(addr, &record).await;
        assert_ne!(
            reply.first(),
            Some(&0x16),
            "a TLS 1.2 ClientHello must not get a ServerHello"
        );
        running.shutdown().await;
    }

    #[tokio::test]
    async fn plaintext_on_tls_listener_closed_without_reply() {
        let pki = Pki::new(0o600);
        let dir = tempfile::tempdir().unwrap();
        let running = daemon::start(&direct(dir.path(), Some(&pki), true), true, false)
            .await
            .unwrap();
        let addr = loopback(running.automation().unwrap().hooks_addr().unwrap());
        for bytes in [
            &b"GET /healthz HTTP/1.1\r\nHost: localhost\r\n\r\n"[..],
            &b"POST /hooks/shop HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\n\r\n"[..],
            &[0x17, 3, 3, 0, 1, 0][..],
        ] {
            let reply = raw(addr, bytes).await;
            assert!(reply.is_empty(), "plaintext got {} bytes", reply.len());
        }
        // The positive control: over TLS the same request is answered.
        let mut tls = pki
            .client()
            .connect(
                ServerName::try_from("localhost").unwrap(),
                TcpStream::connect(addr).await.unwrap(),
            )
            .await
            .unwrap();
        tls.write_all(b"GET /healthz HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .await
            .unwrap();
        let mut out = Vec::new();
        let _ = tls.read_to_end(&mut out).await;
        assert!(
            out.starts_with(b"HTTP/1.1 200"),
            "{}",
            String::from_utf8_lossy(&out)
        );
        running.shutdown().await;
    }

    /// There is no reload (out of scope for this package): the identity is read once at start,
    /// so replacing or breaking the files later changes nothing for the running listener (it
    /// keeps the old identity), and a start with a broken file stops (`unusable_identity_stops_the_start`).
    #[tokio::test]
    async fn cert_reload_failure_keeps_old_or_stops() {
        let pki = Pki::new(0o600);
        let dir = tempfile::tempdir().unwrap();
        let running = daemon::start(&direct(dir.path(), Some(&pki), true), true, false)
            .await
            .unwrap();
        let addr = loopback(running.automation().unwrap().hooks_addr().unwrap());
        std::fs::write(pki.dir.path().join("cert.pem"), b"garbage").unwrap();
        std::fs::write(pki.dir.path().join("key.pem"), b"garbage").unwrap();
        // Still the old identity, still TLS 1.3 (the client trusts only the old certificate).
        let tls = pki
            .client()
            .connect(
                ServerName::try_from("localhost").unwrap(),
                TcpStream::connect(addr).await.unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            tls.get_ref().1.protocol_version(),
            Some(rustls::ProtocolVersion::TLSv1_3)
        );
        running.shutdown().await;
        // A restart with the broken files stops.
        let again = tempfile::tempdir().unwrap();
        refused(&direct(again.path(), Some(&pki), true)).await;
    }

    #[test]
    fn tls_section_is_checked_and_redacted() {
        let dir = tempfile::tempdir().unwrap();
        let head = "[automation]\nenabled = true\n[automation.hooks.tls]\n";
        // Relative paths, one file for both, and unknown keys are refused.
        for body in [
            "cert = \"cert.pem\"\nkey = \"/abs/key.pem\"\n",
            "cert = \"/abs/cert.pem\"\nkey = \"key.pem\"\n",
            "cert = \"/abs/same.pem\"\nkey = \"/abs/same.pem\"\n",
            "cert = \"/abs/cert.pem\"\nkey = \"/abs/key.pem\"\nmode = \"self-signed\"\n",
            "cert = \"/abs/cert.pem\"\n",
        ] {
            invalid(load(
                dir.path(),
                &format!("{head}{body}"),
                &[],
                &Overrides::default(),
            ));
        }
        // TLS on a loopback address is allowed; the key path never reaches a Debug print.
        let config = load(
            dir.path(),
            &format!("{head}cert = \"/abs/cert.pem\"\nkey = \"/abs/KEYFILE-CANARY.pem\"\n"),
            &[],
            &Overrides::default(),
        )
        .unwrap();
        assert!(!format!("{config:?}").contains("KEYFILE-CANARY"));
        // A Unix listener has no TLS, and a direct exposure needs a remote address.
        let unix = "[automation.hooks]\nlisten = \"unix:/tmp/x.sock\"\nallowed_hosts = [\"h.example\"]\n\
                    [automation.hooks.tls]\ncert = \"/abs/cert.pem\"\nkey = \"/abs/key.pem\"\n";
        invalid(load(
            dir.path(),
            &format!("[automation]\nenabled = true\n{unix}"),
            &[],
            &Overrides::default(),
        ));
        invalid(load(
            dir.path(),
            "[automation]\nenabled = true\n[automation.hooks]\nexposure = \"direct\"\n",
            &[],
            &Overrides::default(),
        ));
    }

    /// Every way a non-loopback listener can be unsafe is refused at load with the registry
    /// code, whichever other part of the section is also wrong (the address gate runs first).
    #[test]
    fn every_unsafe_listener_configuration_carries_the_registry_code() {
        let dir = tempfile::tempdir().unwrap();
        let pki = Pki::new(0o600);
        let tls = format!(
            "[automation.hooks.tls]\ncert = {:?}\nkey = {:?}\n",
            pki.dir.path().join("cert.pem").display().to_string(),
            pki.dir.path().join("key.pem").display().to_string()
        );
        let head = "[automation]\nenabled = true\n[automation.hooks]\nlisten = \"10.0.0.5:8633\"\n";
        let cases = [
            ("bare listen", head.to_owned()),
            ("flag only", format!("{head}allow_non_loopback = true\n")),
            (
                "flag and TLS, exposure local",
                format!("{head}allow_non_loopback = true\nallowed_hosts = [\"h.example\"]\n{tls}"),
            ),
            (
                "direct and flag, no hosts, no TLS",
                format!("{head}exposure = \"direct\"\nallow_non_loopback = true\n"),
            ),
            (
                "direct, flag and TLS, no hosts",
                format!("{head}exposure = \"direct\"\nallow_non_loopback = true\n{tls}"),
            ),
            (
                "direct, hosts and TLS, no flag",
                format!("{head}exposure = \"direct\"\nallowed_hosts = [\"h.example\"]\n{tls}"),
            ),
            (
                "tunnel exposure on a remote address",
                format!(
                    "{head}exposure = \"tunnel\"\nallow_non_loopback = true\n\
                     trusted_proxies = [\"127.0.0.1/32\"]\nsource_ip_header = \"x-forwarded-for\"\n\
                     allowed_hosts = [\"h.example\"]\n{tls}"
                ),
            ),
        ];
        for (name, text) in cases {
            let message = invalid(load(dir.path(), &text, &[], &Overrides::default()));
            assert!(message.contains("E_INSECURE_CHANNEL"), "{name}: {message}");
            // A fixed sentence: neither the address nor a path.
            assert!(!message.contains("10.0.0.5"), "{name}: {message}");
            assert!(!message.contains("key.pem"), "{name}: {message}");
        }
    }

    /// The certificate and key of the listener are protected paths: no input directory may
    /// contain or sit above them (the guide says so).
    #[test]
    fn hooks_tls_files_are_protected_paths() {
        // The identity lives in `outer/inner`, away from the data directory.
        let outer = tempfile::tempdir().unwrap();
        // Input directories must be given in canonical form (`/var` is a link on macOS).
        let outer_path = std::fs::canonicalize(outer.path()).unwrap();
        let inner = outer_path.join("inner");
        std::fs::create_dir(&inner).unwrap();
        std::fs::write(inner.join("cert.pem"), b"x").unwrap();
        std::fs::write(inner.join("key.pem"), b"x").unwrap();
        let data = tempfile::tempdir().unwrap();
        let mut with_tls = base(data.path());
        with_tls.automation.hooks.tls = Some(HooksTlsSection {
            cert: inner.join("cert.pem"),
            key: inner.join("key.pem"),
        });
        let without = base(data.path());
        for dir in [inner.clone(), outer_path.clone()] {
            let dirs = std::slice::from_ref(&dir);
            assert!(
                reyind::api::InputDirs::new(dirs, &reyind::config::protected_paths(&with_tls))
                    .is_err(),
                "{} was accepted next to the TLS files",
                dir.display()
            );
            // The same directory is fine when no TLS section names files in it.
            assert!(
                reyind::api::InputDirs::new(dirs, &reyind::config::protected_paths(&without))
                    .is_ok(),
                "{} was refused without a TLS section",
                dir.display()
            );
        }
    }

    /// One source flooding connections must not starve another on a direct listener, end to
    /// end through the daemon (the library test is `inbound_bind::one_source_flood...`).
    /// Measured before the fix: 1 of 20 requests of the other source got through.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn direct_listener_flood_from_one_source_does_not_starve_another() {
        // `[::]` with `::1` as the attacker; skipped where the host has no IPv6 loopback (the
        // library test also covers a `127.0.0.2` source on Linux).
        let probe = tokio::net::TcpListener::bind("[::]:0").await;
        let reachable = match &probe {
            Ok(l) => tokio::time::timeout(
                std::time::Duration::from_secs(1),
                TcpStream::connect((
                    std::net::Ipv6Addr::LOCALHOST,
                    l.local_addr().unwrap().port(),
                )),
            )
            .await
            .is_ok_and(|r| r.is_ok()),
            Err(_) => false,
        };
        drop(probe);
        if !reachable {
            eprintln!("skipped: the host has no IPv6 loopback");
            return;
        }
        let pki = Pki::new(0o600);
        let dir = tempfile::tempdir().unwrap();
        let mut config = direct(dir.path(), Some(&pki), true);
        config.automation.hooks.listen = "[::]:0".into();
        let running = daemon::start(&config, true, false).await.unwrap();
        let port = running.automation().unwrap().hooks_addr().unwrap().port();
        let victim = SocketAddr::from(([127, 0, 0, 1], port));
        let attacker = SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, port));

        let healthz = |pki: &Pki| {
            let connector = pki.client();
            async move {
                let work = async {
                    let s = TcpStream::connect(victim).await.ok()?;
                    let mut tls = connector
                        .connect(ServerName::try_from("localhost").unwrap(), s)
                        .await
                        .ok()?;
                    tls.write_all(b"GET /healthz HTTP/1.1\r\nHost: localhost\r\n\r\n")
                        .await
                        .ok()?;
                    let mut out = Vec::new();
                    let _ = tls.read_to_end(&mut out).await;
                    Some(out.starts_with(b"HTTP/1.1 200"))
                };
                tokio::time::timeout(std::time::Duration::from_secs(3), work)
                    .await
                    .ok()
                    .flatten()
                    .unwrap_or(false)
            }
        };
        for _ in 0..5 {
            assert!(healthz(&pki).await);
        }
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flood = {
            let stop = Arc::clone(&stop);
            tokio::spawn(async move {
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    let _ = tokio::time::timeout(
                        std::time::Duration::from_millis(200),
                        TcpStream::connect(attacker),
                    )
                    .await;
                    tokio::task::yield_now().await;
                }
            })
        };
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        let mut served = 0;
        for _ in 0..20 {
            if healthz(&pki).await {
                served += 1;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let _ = flood.await;
        assert!(served >= 18, "only {served} of 20 requests were served");
        running.shutdown().await;
    }
}
