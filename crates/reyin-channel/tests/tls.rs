//! TLS tests over in-memory pipes: no sockets, fake certificates, no network (CH-4 to CH-7).
//!
//! Threats: verification disabled or trust injected, name and
//! validity gaps, pinning, TLS 1.2, drifting configuration.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use rcgen::{CertificateParams, KeyPair, SanType};
use reyin_channel::tls::{self, CHANNEL_KINDS, roots_policy};
use reyin_channel::{EndpointPolicy, Pin, Trust};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName};
use rustls::{ClientConfig, ProtocolVersion, ServerConfig};
use sha2::{Digest, Sha256};
use tokio_rustls::{TlsAcceptor, TlsConnector};

struct TestCert {
    der: CertificateDer<'static>,
    key: Vec<u8>,
    pem: String,
}

impl TestCert {
    fn new(names: &[&str], ips: &[&str], valid: (i32, i32)) -> Self {
        let mut params = CertificateParams::default();
        params.subject_alt_names = names
            .iter()
            .map(|name| SanType::DnsName((*name).try_into().unwrap()))
            .chain(ips.iter().map(|ip| SanType::IpAddress(ip.parse().unwrap())))
            .collect();
        params.not_before = rcgen::date_time_ymd(valid.0, 1, 1);
        params.not_after = rcgen::date_time_ymd(valid.1, 1, 1);
        let key = KeyPair::generate().unwrap();
        let cert = params.self_signed(&key).unwrap();
        Self {
            der: cert.der().clone(),
            key: key.serialize_der(),
            pem: cert.pem(),
        }
    }

    fn good(name: &str) -> Self {
        Self::new(&[name], &[], (2020, 2090))
    }

    fn fingerprint(&self) -> [u8; 32] {
        Sha256::digest(self.der.as_ref()).into()
    }

    fn server(&self) -> Arc<ServerConfig> {
        tls::server_config(
            vec![self.der.clone()],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(self.key.clone())),
        )
        .unwrap()
    }

    fn roots(&self) -> Trust {
        Trust::Roots(vec![self.der.clone()])
    }

    fn pin(&self, host: &str) -> Trust {
        let endpoint =
            EndpointPolicy::check_websocket(&format!("wss://{host}/sync"), true).unwrap();
        Trust::Pinned(Pin::new(&endpoint, self.fingerprint()).unwrap())
    }
}

fn name(text: &str) -> ServerName<'static> {
    ServerName::try_from(text.to_string()).unwrap()
}

/// Run one handshake over an in-memory pipe; returns the client's view.
async fn handshake(
    client: Arc<ClientConfig>,
    server: Arc<ServerConfig>,
    server_name: ServerName<'static>,
) -> Result<ProtocolVersion, std::io::Error> {
    let (client_io, server_io) = tokio::io::duplex(1 << 16);
    let acceptor = TlsAcceptor::from(server);
    let task = tokio::spawn(async move {
        let _ = acceptor.accept(server_io).await;
    });
    let result = TlsConnector::from(client)
        .connect(server_name, client_io)
        .await
        .map(|stream| stream.get_ref().1.protocol_version().expect("version"));
    let _ = task.await;
    result
}

fn tls12_only_server(cert: &TestCert) -> Arc<ServerConfig> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS12])
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.der.clone()],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(cert.key.clone())),
        )
        .unwrap();
    Arc::new(config)
}

// ---- TLS 1.3 only (CH-4) ---------------------------------------------------------

#[tokio::test]
async fn tls13_negotiated() {
    let cert = TestCert::good("hub.example");
    let client = tls::client_config(cert.roots()).unwrap();
    let version = handshake(client, cert.server(), name("hub.example"))
        .await
        .unwrap();
    assert_eq!(version, ProtocolVersion::TLSv1_3);
}

#[tokio::test]
async fn tls12_only_peer_refused() {
    let cert = TestCert::good("hub.example");
    for trust in [cert.roots(), cert.pin("hub.example")] {
        let client = tls::client_config(trust).unwrap();
        let result = handshake(client, tls12_only_server(&cert), name("hub.example")).await;
        assert!(result.is_err(), "a TLS 1.2-only peer was accepted");
    }
}

/// The server builder is TLS 1.3 only too: a TLS 1.2-only client cannot connect.
#[tokio::test]
async fn tls12_only_client_refused_by_server() {
    let cert = TestCert::good("hub.example");
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut roots = rustls::RootCertStore::empty();
    roots.add(cert.der.clone()).unwrap();
    let client = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS12])
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let result = handshake(Arc::new(client), cert.server(), name("hub.example")).await;
    assert!(result.is_err());
}

// ---- name, validity, trust (CH-5) --------------------------------------------------

#[tokio::test]
async fn wrong_name_refused() {
    let cert = TestCert::good("hub.example");
    let client = tls::client_config(cert.roots()).unwrap();
    for other in ["other.example", "hub.example.evil", "sub.hub.example"] {
        let result = handshake(client.clone(), cert.server(), name(other)).await;
        assert!(result.is_err(), "{other} accepted");
    }
    handshake(client, cert.server(), name("hub.example"))
        .await
        .unwrap();
}

#[tokio::test]
async fn expired_refused() {
    let expired = TestCert::new(&["hub.example"], &[], (1990, 2000));
    let client = tls::client_config(expired.roots()).unwrap();
    assert!(
        handshake(client, expired.server(), name("hub.example"))
            .await
            .is_err()
    );
    let future = TestCert::new(&["hub.example"], &[], (2090, 2095));
    let client = tls::client_config(future.roots()).unwrap();
    assert!(
        handshake(client, future.server(), name("hub.example"))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn self_signed_refused_without_pin() {
    let cert = TestCert::good("hub.example");
    let client = tls::client_config(Trust::PublicRoots).unwrap();
    assert!(
        handshake(client, cert.server(), name("hub.example"))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn ip_literal_needs_ip_name() {
    // a certificate that names only a DNS name does not serve an IP-literal URL
    let dns_only = TestCert::new(&["localhost", "127.0.0.1"], &[], (2020, 2090));
    let client = tls::client_config(dns_only.roots()).unwrap();
    let ip = ServerName::try_from("127.0.0.1").unwrap().to_owned();
    assert!(
        handshake(client, dns_only.server(), ip.clone())
            .await
            .is_err(),
        "a DNS name that looks like an IP must not satisfy an IP literal"
    );
    let with_ip = TestCert::new(&[], &["127.0.0.1"], (2020, 2090));
    let client = tls::client_config(with_ip.roots()).unwrap();
    handshake(client, with_ip.server(), ip).await.unwrap();
}

// ---- pins (CH-7) -------------------------------------------------------------------

#[tokio::test]
async fn pin_accepts_exactly_the_pinned_leaf() {
    let cert = TestCert::good("hub.example");
    let client = tls::client_config(cert.pin("hub.example")).unwrap();
    let version = handshake(client, cert.server(), name("hub.example"))
        .await
        .unwrap();
    assert_eq!(version, ProtocolVersion::TLSv1_3);
}

#[tokio::test]
async fn pin_mismatch_refused() {
    let cert = TestCert::good("hub.example");
    let other = TestCert::good("hub.example");
    // a pin for `other` does not accept `cert`, even for the same name
    let client = tls::client_config(other.pin("hub.example")).unwrap();
    assert!(
        handshake(client, cert.server(), name("hub.example"))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn pinned_expired_refused() {
    let expired = TestCert::new(&["hub.example"], &[], (1990, 2000));
    let client = tls::client_config(expired.pin("hub.example")).unwrap();
    assert!(
        handshake(client, expired.server(), name("hub.example"))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn pin_never_applies_to_other_host() {
    let cert = TestCert::good("hub.example");
    let client = tls::client_config(cert.pin("hub.example")).unwrap();
    for other in ["other.example", "hub.example.evil"] {
        assert!(
            handshake(client.clone(), cert.server(), name(other))
                .await
                .is_err(),
            "pin applied to {other}"
        );
    }
    // and a pin never replaces the chain check for a host without a pin
    let public = tls::client_config(Trust::PublicRoots).unwrap();
    assert!(
        handshake(public, cert.server(), name("hub.example"))
            .await
            .is_err()
    );
}

// ---- environment names have no effect (CH-5, CH-6) --------------------------------

/// Spawn this test binary to run `child` with `env` set; the process environment
/// is set on the child only, so no `unsafe` is needed here.
fn run_child(child: &str, env: &[(&str, String)]) {
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", child, "--nocapture", "--test-threads=1"])
        .env("REYIN_TEST_CHILD", "1")
        .envs(env.iter().map(|(k, v)| (*k, v.as_str())))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{child} failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("1 passed"),
        "{child} did not run"
    );
}

fn in_child() -> bool {
    std::env::var_os("REYIN_TEST_CHILD").is_some()
}

fn write_cert_dir(cert: &TestCert) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("cert.der"), cert.der.as_ref()).unwrap();
    std::fs::write(dir.path().join("key.der"), &cert.key).unwrap();
    std::fs::write(dir.path().join("cert.pem"), &cert.pem).unwrap();
    dir
}

fn cert_from_dir(dir: &Path) -> TestCert {
    TestCert {
        der: CertificateDer::from(std::fs::read(dir.join("cert.der")).unwrap()),
        key: std::fs::read(dir.join("key.der")).unwrap(),
        pem: String::new(),
    }
}

fn dir_from_env() -> PathBuf {
    PathBuf::from(std::env::var("REYIN_TEST_CERT_DIR").unwrap())
}

/// Child: with the environment set by the parent, a certificate that no
/// bundled root signed is still refused, by roots and by pin-less public trust.
#[tokio::test]
async fn child_bad_certificate_still_fails() {
    if !in_child() {
        return;
    }
    let cert = cert_from_dir(&dir_from_env());
    let client = tls::client_config(Trust::PublicRoots).unwrap();
    let result = handshake(client, cert.server(), name("hub.example")).await;
    assert!(
        result.is_err(),
        "the environment changed certificate verification"
    );
}

/// CH-5: the switches of other stacks do nothing here.
#[test]
fn insecure_env_names_have_no_effect() {
    let cert = TestCert::good("hub.example");
    let dir = write_cert_dir(&cert);
    run_child(
        "child_bad_certificate_still_fails",
        &[
            ("REYIN_TEST_CERT_DIR", dir.path().display().to_string()),
            ("NODE_TLS_REJECT_UNAUTHORIZED", "0".into()),
            ("PYTHONHTTPSVERIFY", "0".into()),
            ("REYIN_INSECURE", "1".into()),
            ("SSL_NO_VERIFY", "1".into()),
            ("CURL_CA_BUNDLE", String::new()),
            ("RUSTLS_DANGEROUS", "1".into()),
        ],
    );
}

/// CH-6: `SSL_CERT_FILE` and `SSL_CERT_DIR` add no trust.
#[test]
fn ssl_cert_env_ignored() {
    let cert = TestCert::good("hub.example");
    let dir = write_cert_dir(&cert);
    run_child(
        "child_bad_certificate_still_fails",
        &[
            ("REYIN_TEST_CERT_DIR", dir.path().display().to_string()),
            (
                "SSL_CERT_FILE",
                dir.path().join("cert.pem").display().to_string(),
            ),
            ("SSL_CERT_DIR", dir.path().display().to_string()),
        ],
    );
}

/// Child: key logging stays off even with `SSLKEYLOGFILE` set.
#[test]
fn child_keylog_off() {
    if !in_child() {
        return;
    }
    let cert = TestCert::good("hub.example");
    for trust in [Trust::PublicRoots, cert.roots(), cert.pin("hub.example")] {
        let client = tls::client_config(trust).unwrap();
        assert!(!client.key_log.will_log("CLIENT_RANDOM"));
        assert!(!client.key_log.will_log("CLIENT_TRAFFIC_SECRET_0"));
    }
    let server = cert.server();
    assert!(!server.key_log.will_log("CLIENT_RANDOM"));
    assert!(!server.key_log.will_log("SERVER_TRAFFIC_SECRET_0"));
}

/// CH-6: `SSLKEYLOGFILE` has no effect.
#[test]
fn keylog_disabled() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("keys.log");
    run_child(
        "child_keylog_off",
        &[("SSLKEYLOGFILE", log.display().to_string())],
    );
    assert!(!log.exists(), "a key log file was written");
}

// ---- tables and the public surface (CH-4, CH-5, CH-6) -----------------------------

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// CH-6: the roots policy per channel kind in the registry equals the code.
#[test]
fn roots_policy_per_channel_table() {
    let Ok(text) = std::fs::read_to_string(repo_root().join("docs/security/channels.md")) else {
        assert!(
            !repo_root().join("docs/security").is_dir(),
            "docs/security/channels.md is missing"
        );
        return;
    };
    let section = text
        .split("## Trust anchors per channel kind")
        .nth(1)
        .expect("trust anchor section")
        .split("\n## ")
        .next()
        .unwrap();
    let mut rows = Vec::new();
    for line in section.lines().filter(|l| l.starts_with('|')) {
        let cells: Vec<&str> = line.trim_matches('|').split('|').map(str::trim).collect();
        if cells.len() >= 2 && !cells[0].starts_with('-') && cells[0] != "Channel kind" {
            rows.push((cells[0].trim_matches('`').to_string(), cells[1].to_string()));
        }
    }
    assert_eq!(rows.len(), CHANNEL_KINDS.len(), "one row per channel kind");
    for kind in CHANNEL_KINDS {
        let policy = roots_policy(kind).name();
        assert!(
            rows.iter().any(|(k, p)| k == kind.name() && p == policy),
            "registry row for {} must say {policy:?}",
            kind.name()
        );
    }
}

// ---- the public surface (CH-5) -----------------------------------------------------

/// Blank string literals and comments so braces and words inside them are ignored.
fn blank(source: &str) -> String {
    let chars: Vec<char> = source.chars().collect();
    let mut out = String::with_capacity(source.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '/' && chars.get(i + 1) == Some(&'/') {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
        } else if c == '"' {
            i += 1;
            while i < chars.len() && chars[i] != '"' {
                i += if chars[i] == '\\' { 2 } else { 1 };
            }
            i += 1;
            out.push_str("\"\"");
        } else if c == '\'' && chars.get(i + 2) == Some(&'\'') {
            i += 3;
            out.push_str("' '");
        } else {
            out.push(c);
            i += 1;
        }
    }
    out
}

/// The text of the production part of a source file: everything before the first
/// `#[cfg(test)]` that introduces a `mod`.
fn production_part(source: &str) -> &str {
    let mut search = 0;
    while let Some(at) = source[search..].find("#[cfg(test)]") {
        let start = search + at;
        let rest = source[start + "#[cfg(test)]".len()..].trim_start();
        let mut rest = rest;
        while rest.starts_with("#[") {
            rest = rest[rest.find(']').map_or(rest.len(), |n| n + 1)..].trim_start();
        }
        if rest.starts_with("mod ") {
            return &source[..start];
        }
        search = start + 1;
    }
    source
}

/// Split `text` on top-level commas (not inside brackets or braces).
fn split_top_level(text: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut depth = 0i32;
    let mut current = String::new();
    for c in text.chars() {
        match c {
            '(' | '[' | '{' | '<' => depth += 1,
            ')' | ']' | '}' | '>' => depth -= 1,
            _ => {}
        }
        if c == ',' && depth == 0 {
            parts.push(std::mem::take(&mut current));
        } else {
            current.push(c);
        }
    }
    parts.push(current);
    parts
        .into_iter()
        .map(|part| strip_attributes(part.trim()))
        .filter(|part| !part.is_empty())
        .collect()
}

fn strip_attributes(text: &str) -> String {
    let mut rest = text.trim();
    while rest.starts_with("#[") {
        rest = rest[rest.find(']').map_or(rest.len(), |n| n + 1)..].trim_start();
    }
    rest.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The body between the braces that open at `open` (index of `{`).
fn braced_body(text: &str, open: usize) -> &str {
    let mut depth = 0;
    for (offset, c) in text[open..].char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return &text[open + 1..open + offset];
                }
            }
            _ => {}
        }
    }
    &text[open + 1..]
}

/// Every public item of a module: free and associated items with their whole signature,
/// the variants of every public enum and the public fields of every public struct.
fn public_api_of(source: &str, module: &str) -> Vec<String> {
    let code = blank(production_part(source));
    let mut items = Vec::new();
    // declarations: collect until `{` or `;`
    let bytes = code.as_str();
    let mut pos = 0;
    while let Some(found) = bytes[pos..].find("pub ") {
        let start = pos + found;
        pos = start + 4;
        let boundary = start == 0
            || !bytes.as_bytes()[start - 1].is_ascii_alphanumeric()
                && bytes.as_bytes()[start - 1] != b'_';
        let rest = &bytes[start + 4..];
        if !boundary || rest.starts_with('(') {
            continue;
        }
        let kind = [
            "fn ",
            "const fn ",
            "async fn ",
            "unsafe fn ",
            "struct ",
            "enum ",
            "const ",
            "static ",
            "trait ",
            "type ",
            "use ",
            "mod ",
        ]
        .iter()
        .find(|k| rest.starts_with(**k));
        let Some(kind) = kind else {
            continue; // a field: handled with its struct
        };
        let terminators: &[char] = if (kind.starts_with("const") && !kind.ends_with("fn "))
            || kind.starts_with("static")
        {
            &['=', ';']
        } else if kind.starts_with("type") || kind.starts_with("use") {
            &[';']
        } else {
            &['{', ';']
        };
        let mut depth = 0i32;
        let end = rest
            .char_indices()
            .find(|(_, c)| {
                match c {
                    '[' | '(' => depth += 1,
                    ']' | ')' => depth -= 1,
                    _ => {}
                }
                depth == 0 && terminators.contains(c)
            })
            .map_or(rest.len(), |(n, _)| n);
        let head = rest[..end].split_whitespace().collect::<Vec<_>>().join(" ");
        items.push(format!("{module}: pub {head}"));
        let brace_at = start + 4 + end;
        if code.as_bytes().get(brace_at) == Some(&b'{') {
            let name = head
                .split(|c: char| !(c.is_alphanumeric() || c == '_'))
                .nth(1)
                .unwrap_or("")
                .to_string();
            let body = braced_body(&code, brace_at);
            if *kind == "enum " {
                for variant in split_top_level(body) {
                    items.push(format!("{module}: enum {name} variant {variant}"));
                }
            } else if *kind == "struct " {
                for field in split_top_level(body) {
                    if let Some(field) = field
                        .strip_prefix("pub ")
                        .filter(|field| !field.starts_with('('))
                    {
                        items.push(format!("{module}: struct {name} pub field {field}"));
                    }
                }
            }
        }
    }
    items.sort();
    items.dedup();
    items
}

const WEAKENING_WORDS: [&str; 16] = [
    "insecure",
    "danger",
    "skip",
    "disable",
    "noverif",
    "no_verif",
    "unverified",
    "accept_any",
    "acceptany",
    "accept_invalid",
    "allow_invalid",
    "allow_plain",
    "verify_off",
    "keylog",
    "env",
    "trustall",
];

/// Entries whose name or type spells a way to weaken verification.
fn weakening_entries(items: &[String]) -> Vec<String> {
    items
        .iter()
        .filter(|item| {
            let head = item.split(" = ").next().unwrap_or(item).to_lowercase();
            WEAKENING_WORDS.iter().any(|word| head.contains(word))
        })
        .cloned()
        .collect()
}

/// CH-5, the mutation check: the scan sees enum variants and public fields, so adding a
/// weakening option such as `Trust::NoVerify` or `pub insecure: bool` fails the test.
#[test]
fn public_api_scan_catches_a_weakening_option() {
    let clean = "pub enum Trust { PublicRoots, Roots(Vec<u8>) }\npub struct Config { pub name: String, secret: bool }\npub fn client_config(t: Trust) -> u8 { 0 }\n";
    let items = public_api_of(clean, "m");
    assert!(
        items.contains(&"m: enum Trust variant PublicRoots".to_string()),
        "{items:?}"
    );
    assert!(
        items.contains(&"m: struct Config pub field name: String".to_string()),
        "{items:?}"
    );
    assert!(
        items
            .iter()
            .any(|i| i.starts_with("m: pub fn client_config(t: Trust) -> u8"))
    );
    assert!(weakening_entries(&items).is_empty());

    for (what, source) in [
        (
            "an enum variant",
            "pub enum Trust { PublicRoots, NoVerify }",
        ),
        (
            "a variant with data",
            "pub enum Trust { PublicRoots, AcceptAny(bool) }",
        ),
        (
            "a public field",
            "pub struct Options { pub insecure: bool }",
        ),
        (
            "a skip flag",
            "pub struct Options { pub skip_name_check: bool }",
        ),
        ("a function", "pub fn disable_verification() {}"),
        ("an environment hook", "pub enum Roots { FromEnv }"),
        (
            "after a cfg(test) attribute on an item",
            "#[cfg(test)]\nfn helper() {}\npub enum Trust { PublicRoots, Insecure }",
        ),
    ] {
        let items = public_api_of(source, "m");
        assert!(
            !weakening_entries(&items).is_empty(),
            "{what} was not caught: {items:?}"
        );
    }
    // text in strings and comments is not an item
    assert!(
        public_api_of(
            "// pub enum X { NoVerify }\nconst S: &str = \"pub fn insecure() {}\";",
            "m"
        )
        .is_empty()
    );
}

/// CH-5: no option, flag or parameter of the public API weakens verification; and the
/// public surface (items, enum variants, public fields) changes only with a reviewed
/// snapshot update (`REYIN_BLESS=1`).
#[test]
fn no_insecure_option_in_api() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files: Vec<_> = std::fs::read_dir(&src)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    files.sort();
    let mut items = Vec::new();
    for file in files {
        let text = std::fs::read_to_string(&file).unwrap();
        let module = file.file_stem().unwrap().to_string_lossy().to_string();
        items.extend(public_api_of(&text, &module));
    }
    items.sort();
    let weakening = weakening_entries(&items);
    assert!(
        weakening.is_empty(),
        "public items that can weaken verification: {weakening:?}"
    );
    let snapshot_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/public-api.txt");
    let current = items.join("\n") + "\n";
    if std::env::var_os("REYIN_BLESS").is_some() {
        std::fs::write(&snapshot_path, &current).unwrap();
    }
    let expected = std::fs::read_to_string(&snapshot_path).unwrap_or_default();
    assert_eq!(
        current, expected,
        "the public API changed; review it for a weakening option, then REYIN_BLESS=1 cargo test"
    );
}

/// CH-4: no TLS configuration in the shared builder crate, `reyin-sync`, `reyin-connect`,
/// `reyin-ipp` or the bindings takes a library default protocol list (`scripts/check-channels`
/// covers every other crate: a builder outside the shared crate needs a `pending` row).
#[test]
fn no_default_versions_in_workspace() {
    let root = repo_root();
    let mut offenders = Vec::new();
    for dir in [
        "crates/reyin-channel/src",
        "crates/reyin-sync/src",
        "crates/reyin-connect/src",
        "crates/reyin-ipp/src",
        "bindings",
    ] {
        walk(&root.join(dir), &mut |path| {
            if path.extension().is_some_and(|e| e == "rs") {
                let text = std::fs::read_to_string(path).unwrap_or_default();
                let production = text.split("#[cfg(test)]").next().unwrap_or("");
                for pattern in [
                    "ClientConfig::builder()",
                    "ServerConfig::builder()",
                    "with_safe_defaults",
                    "with_safe_default_protocol_versions",
                ] {
                    if production.contains(pattern) {
                        offenders.push(format!("{}: {pattern}", path.display()));
                    }
                }
            }
        });
    }
    assert!(offenders.is_empty(), "{offenders:?}");
}

fn walk(dir: &Path, visit: &mut dyn FnMut(&Path)) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if entry.file_name() == "target" {
            continue;
        }
        if path.is_dir() {
            walk(&path, visit);
        } else {
            visit(&path);
        }
    }
}
