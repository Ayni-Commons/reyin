//! Channel-policy tests: the endpoint matrix (CH-2) and the registry gate (CH-1, CH-15).
//!
//! Threats: downgrade to plaintext, plaintext loopback, drift.

#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};
use std::process::Command;

use reyin_channel::{ChannelError, ERROR_CODE, EndpointPolicy};

/// Text after the scheme separator that must never reach a plaintext connection.
const PLAINTEXT_REFUSED: &[&str] = &[
    // names, including localhost, are never loopback literals
    "example.com/sync",
    "localhost",
    "LOCALHOST:80",
    "localhost.:80",
    "printer.internal.example:80", // a fake resolver could map this to a private address; never resolved
    "ip6-localhost",
    // look-alikes and userinfo tricks
    "127.0.0.1.example.com",
    "127.0.0.1.example",
    "localhost@example.com",
    "127.0.0.1@example.com",
    "example.com@127.0.0.1",
    "user:pass@127.0.0.1:80",
    "127.0.0.1:80@example.com",
    "127.0.0.1\\@example.com",
    "example.com\\@127.0.0.1",
    // mapped, wildcard, other private and link-local addresses
    "[::ffff:10.0.0.1]",
    "[::ffff:a00:1]",
    "[::ffff:0.0.0.0]",
    "[::]",
    "0.0.0.0",
    "10.0.0.1",
    "192.168.1.5:80",
    "169.254.1.1",
    "[fe80::1]",
    "[2001:db8::1]",
    "8.8.8.8",
    // legacy numeric spellings other parsers read as 127.0.0.1
    "127.1",
    "127.0.1",
    "0x7f.0.0.1",
    "0x7f000001",
    "2130706433",
    "017700000001",
    "127.0.0.01",
    "127.000.000.001",
    "0177.0.0.1",
    "127。0.0.1",
    // trailing dot, empty labels, percent encoding, non-ASCII
    "127.0.0.1.",
    ".127.0.0.1",
    "127..0.0.1",
    "127%2e0.0.1",
    "%31%32%37.0.0.1",
    "127.0.0.1%00",
    "１２７.0.0.1",
    "münchen.example",
    // ports
    "127.0.0.1:0",
    "127.0.0.1:",
    "127.0.0.1:00080",
    "127.0.0.1:+80",
    "127.0.0.1:65536",
    "127.0.0.1:99999",
    "127.0.0.1:8a",
    "127.0.0.1:80:80",
    // IPv6 shapes
    "::1",
    "[::1",
    "[::1]x",
    "[::1]:",
    "[::1%25eth0]",
    "[::1%eth0]",
    "[::1]:80:80",
    "[0:0:0:0:0:0:0:1:1]",
    "[::g]",
    // whitespace, control characters, fragments
    " 127.0.0.1",
    "127.0.0.1 ",
    "\t127.0.0.1",
    "127.0.0.1\n",
    "127.0.0.1\0",
    "127.0.0.1#frag",
    "127.0.0.1/#frag",
    // empty
    "",
    "/",
    ":80",
];

/// Text that is a literal loopback address: the only plaintext exception.
const PLAINTEXT_ALLOWED: &[(&str, &str)] = &[
    ("127.0.0.1", "127.0.0.1"),
    ("127.0.0.1:8484/sync", "127.0.0.1"),
    ("127.255.255.254:1", "127.255.255.254"),
    ("[::1]:9", "[::1]"),
    ("[::ffff:127.0.0.1]:9", "127.0.0.1"),
    ("[0:0:0:0:0:0:0:1]:9", "[::1]"),
];

fn refused(result: Result<reyin_channel::Endpoint, ChannelError>, what: &str) {
    match result {
        Ok(endpoint) => panic!("{what:?} was accepted as {}", endpoint.url()),
        Err(error) => {
            assert_eq!(error.code(), ERROR_CODE);
            assert!(error.to_string().starts_with("insecure channel"), "{error}");
        }
    }
}

/// CH-2 matrix, run against every entry point of the policy (WebSocket, HTTP, bind).
#[test]
fn plaintext_remote_refused_matrix() {
    for scheme in ["ws", "WS", "Ws"] {
        for text in PLAINTEXT_REFUSED {
            let url = format!("{scheme}://{text}");
            refused(EndpointPolicy::check_websocket(&url, false), &url);
        }
    }
    for scheme in ["http", "HTTP"] {
        for text in PLAINTEXT_REFUSED {
            let url = format!("{scheme}://{text}");
            refused(EndpointPolicy::check_http(&url, false), &url);
        }
    }
    // the same text is never rescued by a TLS scheme when it is itself malformed or userinfo-bearing
    for text in [
        "user:pass@example.com",
        "example.com@evil.example",
        "example.com.",
        "example.com:0",
        "[::1",
        "127.1",
    ] {
        refused(
            EndpointPolicy::check_websocket(&format!("wss://{text}"), false),
            text,
        );
    }
    for (text, host) in PLAINTEXT_ALLOWED {
        let endpoint = EndpointPolicy::check_websocket(&format!("ws://{text}"), false).unwrap();
        assert!(endpoint.is_loopback(), "{text}");
        assert_eq!(endpoint.host_text(), *host, "{text}");
        let endpoint = EndpointPolicy::check_http(&format!("HTTP://{text}"), false).unwrap();
        assert!(endpoint.is_loopback());
    }
}

#[test]
fn schemes_outside_the_allow_list_are_refused() {
    for url in [
        "ftp://example.com/",
        "file:///etc/passwd",
        "javascript:alert(1)",
        "wss+ws://example.com",
        "tcp://127.0.0.1:9100",
        "ssh://example.com",
        "reyin-pair:v1?hub=wss://example.com",
        "http://127.0.0.1/", // wrong family for a WebSocket call
        "wss:example.com",
        "wss:/example.com",
        "://example.com",
        "example.com",
        "wss//example.com",
    ] {
        refused(EndpointPolicy::check_websocket(url, false), url);
    }
    for url in ["ws://127.0.0.1/", "wss://example.com/"] {
        refused(EndpointPolicy::check_http(url, false), url);
    }
}

#[test]
fn tls_urls_are_canonicalised_and_never_forwarded_as_typed() {
    let endpoint =
        EndpointPolicy::check_websocket("WSS://Hub.EXAMPLE:8443/sync?x=1", false).unwrap();
    assert_eq!(endpoint.url(), "wss://hub.example:8443/sync?x=1");
    let endpoint = EndpointPolicy::check_websocket("wss://xn--mnchen-3ya.example", false).unwrap();
    assert_eq!(endpoint.url(), "wss://xn--mnchen-3ya.example:443/");
    let endpoint = EndpointPolicy::check_websocket("wss://[2001:DB8::1]:8443/", false).unwrap();
    assert_eq!(endpoint.url(), "wss://[2001:db8::1]:8443/");
    let endpoint = EndpointPolicy::check_websocket("wss://203.0.113.9", false).unwrap();
    assert_eq!(endpoint.url(), "wss://203.0.113.9:443/");
    // over-long input is refused before parsing
    let long = format!("wss://{}.example", "a".repeat(3000));
    refused(EndpointPolicy::check_websocket(&long, false), "long");
}

/// CH-7: a pin never combines with a plaintext URL, even at a loopback address.
#[test]
fn pin_with_plaintext_url_refused() {
    for url in ["ws://127.0.0.1:8484/", "ws://[::1]:1/", "ws://example.com/"] {
        let error = EndpointPolicy::check_websocket(url, true).unwrap_err();
        assert!(
            matches!(
                error,
                ChannelError::PinWithPlaintext | ChannelError::PlaintextRemote
            ),
            "{url}: {error:?}"
        );
    }
    assert_eq!(
        EndpointPolicy::check_websocket("ws://127.0.0.1:8484/", true).unwrap_err(),
        ChannelError::PinWithPlaintext
    );
    assert!(EndpointPolicy::check_websocket("wss://hub.example/", true).is_ok());
}

#[test]
fn bind_matrix() {
    for text in [
        "0.0.0.0:631",
        "[::]:631",
        "[::ffff:10.0.0.1]:631",
        "[::ffff:0.0.0.0]:631",
        "192.168.1.20:631",
        "10.0.0.1:631",
        "[fe80::1]:631",
        "localhost:631",
        "127.0.0.1",
        "",
    ] {
        assert!(
            EndpointPolicy::check_bind_text(text, false).is_err(),
            "{text:?} accepted"
        );
    }
    for text in [
        "127.0.0.1:0",
        "[::1]:631",
        "[::ffff:127.0.0.1]:631",
        "127.9.9.9:80",
    ] {
        assert!(
            EndpointPolicy::check_bind_text(text, false).is_ok(),
            "{text}"
        );
    }
    // a non-loopback bind is possible only with TLS configured (CH-11)
    assert!(EndpointPolicy::check_bind_text("0.0.0.0:8443", true).is_ok());
}

// ---- registry gate -------------------------------------------------------------

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Whether the tests run inside the repository (not from a packaged crate). Inside the
/// repository a missing script or registry is a failure, never a silent skip.
/// The full development tree, which carries the security documents (a source snapshot does not).
fn in_repository() -> bool {
    repo_root().join("Cargo.lock").is_file()
        && repo_root().join("crates/reyin-channel").is_dir()
        && repo_root().join("docs/security").is_dir()
}

fn gate(root: &Path) -> Option<std::process::Output> {
    let script = repo_root().join("scripts/check-channels");
    if !script.is_file() {
        assert!(!in_repository(), "scripts/check-channels is missing");
        // built from a packaged crate: the repository scripts are not part of the package
        return None;
    }
    Some(
        Command::new("python3")
            .arg("-I")
            .arg(&script)
            .arg("--root")
            .arg(root)
            .output()
            .expect("python3 is needed for the local gates"),
    )
}

/// CH-1, CH-15: the registry equals the production call sites of the real source tree.
#[test]
fn registry_matches_source() {
    let Some(output) = gate(&repo_root()) else {
        return;
    };
    assert!(
        output.status.success(),
        "scripts/check-channels failed:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// CH-1: a custom verifier (the `dangerous()` call) lives only in the pin module.
#[test]
fn dangerous_only_in_pin_module() {
    let root = repo_root();
    if !in_repository() {
        return;
    }
    let mut offenders = Vec::new();
    for dir in ["crates", "bins", "bindings", "xtask"] {
        walk(&root.join(dir), &mut |path| {
            if path.extension().is_some_and(|e| e == "rs") {
                let text = std::fs::read_to_string(path).unwrap_or_default();
                let marker = [".dangerous", "()"].concat();
                if text.contains(&marker) && !path.ends_with("crates/reyin-channel/src/pin.rs") {
                    offenders.push(path.display().to_string());
                }
            }
        });
    }
    // this test file and the gate fixtures mention the pattern as text only
    offenders.retain(|path| !path.contains("reyin-channel/tests/"));
    assert!(
        offenders.is_empty(),
        "dangerous() outside the pin module: {offenders:?}"
    );
}

fn walk(dir: &Path, visit: &mut dyn FnMut(&Path)) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        if name == "target" || name == "vendor" || name == ".git" {
            continue;
        }
        if path.is_dir() {
            walk(&path, visit);
        } else {
            visit(&path);
        }
    }
}

fn registry_with(calls: &str) -> String {
    format!(
        "\
# Fixture registry

## Channel registry

| ID | Class | Crate | File | Calls | Port | Authentication | State |
|---|---|---|---|---|---|---|---|
| F1 | T | fixture | `crates/fixture/src/lib.rs` | {calls} | 443 | server certificate | ok |

## Exposure: plaintext loopback TCP (class L-TCP)

Fixture text.
"
    )
}

fn fixture(source: &str) -> tempfile::TempDir {
    fixture_with(source, "`TcpStream::connect`")
}

fn fixture_with(source: &str, calls: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("crates/fixture/src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("lib.rs"), source).unwrap();
    let docs = dir.path().join("docs/security");
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::write(docs.join("channels.md"), registry_with(calls)).unwrap();
    dir
}

/// The gate counts calls per registry row. A second call of a registered
/// kind in the same file fails; a row that says `x2` passes with two calls and fails
/// with three; imports and aliases are handled; the other kinds are detected.
#[test]
fn call_counts_and_detection_gaps_fail_the_gate() {
    let one = "async fn a() { let _ = TcpStream::connect(\"x\").await; }\n";
    let Some(output) = gate(fixture(one).path()) else {
        return;
    };
    assert!(output.status.success());

    let two = "async fn a() { let _ = TcpStream::connect(\"x\").await; let _ = TcpStream::connect(\"y\").await; }\n";
    let dir = fixture(two);
    let output = gate(dir.path()).unwrap();
    assert!(
        !output.status.success(),
        "a second call of a registered kind passed"
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("call count differs"));
    // the row that says x2 passes with two calls, and fails with three
    assert!(
        gate(fixture_with(two, "`TcpStream::connect x2`").path())
            .unwrap()
            .status
            .success()
    );
    let three = format!("{two}async fn b() {{ let _ = TcpStream::connect(\"z\").await; }}\n");
    assert!(
        !gate(fixture_with(&three, "`TcpStream::connect x2`").path())
            .unwrap()
            .status
            .success()
    );
    // an import is not a call
    let imported =
        format!("use tokio::net::TcpStream;\nuse std::net::{{TcpListener as _L}};\n{one}");
    assert!(
        !gate(fixture(&imported).path()).unwrap().status.success(),
        "an aliased import passed"
    );
    let plain_import = format!("use tokio::net::{{TcpStream, TcpListener}};\n{one}");
    assert!(
        gate(fixture(&plain_import).path())
            .unwrap()
            .status
            .success()
    );

    for (what, extra) in [
        (
            "an alias of a channel type",
            "use rustls::ClientConfig as Cc;\n",
        ),
        (
            "a TcpSocket",
            "async fn b() { let s = TcpSocket::new_v4().unwrap(); let _ = s.connect(a).await; }\n",
        ),
        (
            "a socket2 socket",
            "fn b() { let _ = socket2::Socket::new(d, t, None); }\n",
        ),
        (
            "a UnixDatagram",
            "fn b() { let _ = UnixDatagram::bind(\"/tmp/x\"); }\n",
        ),
        (
            "a generic custom verifier",
            "impl<T> ServerCertVerifier for Everything<T> {}\n",
        ),
        (
            "a qualified generic verifier",
            "impl<T: Send> rustls::client::danger::ServerCertVerifier for X<T> {}\n",
        ),
        (
            "a call after a byte raw string",
            "fn b() { let _x = br\"\\\"; let _ = TcpListener::bind(\"0.0.0.0:1\"); }\n",
        ),
        (
            "a call after a raw string with hashes",
            "fn b() { let _x = r#\"quote \" inside\"#; let _ = TcpListener::bind(\"0.0.0.0:1\"); }\n",
        ),
    ] {
        let source = format!("{one}{extra}");
        let output = gate(fixture(&source).path()).unwrap();
        assert!(!output.status.success(), "{what} passed the gate");
    }
}

/// CH-11, DMN-8: a file that binds a TCP listener must call the listener check; a mention in
/// a comment, a string or a `cfg(test)` item does not count. A row may list `none` as its calls.
#[test]
fn listener_without_check_fails_gate() {
    let bare = "async fn a() { let _ = TcpListener::bind(\"127.0.0.1:1\").await; }\n";
    let Some(output) = gate(fixture_with(bare, "`TcpListener::bind`").path()) else {
        return;
    };
    assert!(
        !output.status.success(),
        "a listener without the check passed"
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("listener check"));

    for hidden in [
        "// EndpointPolicy::check_bind(a, false)\n",
        "const S: &str = \"check_bind(a)\";\n",
        "#[cfg(test)]\nmod tests { fn t() { check_bind(a, false); } }\n",
    ] {
        let source = format!("{bare}{hidden}");
        let output = gate(fixture_with(&source, "`TcpListener::bind`").path()).unwrap();
        assert!(
            !output.status.success(),
            "a hidden mention passed: {hidden}"
        );
    }

    let checked = "async fn a() { let address = EndpointPolicy::check_bind_text(\"127.0.0.1:1\", false); let _ = TcpListener::bind(address).await; }\n";
    assert!(
        gate(fixture_with(checked, "`TcpListener::bind`").path())
            .unwrap()
            .status
            .success()
    );

    // a definition is not a call; a TcpSocket listener needs the check too; one check per bind
    let definition = "fn check_bind_x(a: u8) {}\nasync fn a() { let _ = TcpListener::bind(\"127.0.0.1:1\").await; }\n";
    assert!(
        !gate(fixture_with(definition, "`TcpListener::bind`").path())
            .unwrap()
            .status
            .success(),
        "a definition counted as a call"
    );
    let socket = "fn a() { let s = TcpSocket::new_v4().unwrap(); let _ = s.bind(x); }\n";
    assert!(
        !gate(fixture_with(socket, "`TcpSocket`").path())
            .unwrap()
            .status
            .success(),
        "a TcpSocket listener without the check passed"
    );
    let checked_socket =
        format!("fn a() {{ let _ = EndpointPolicy::check_bind(x, false); }}\n{socket}");
    assert!(
        gate(fixture_with(&checked_socket, "`TcpSocket`").path())
            .unwrap()
            .status
            .success()
    );
    let two_binds = "fn a() { let _ = check_bind(x, false); }\nasync fn b() { let _ = TcpListener::bind(a).await; let _ = TcpListener::bind(b).await; }\n";
    assert!(
        !gate(fixture_with(two_binds, "`TcpListener::bind x2`").path())
            .unwrap()
            .status
            .success(),
        "two binds with one check passed"
    );

    // a row without calls of its own (a configuration built by the shared builder)
    let quiet = "fn a() {}\n";
    assert!(
        gate(fixture_with(quiet, "none").path())
            .unwrap()
            .status
            .success()
    );
}

/// CH-1: a call site outside the registry fails the gate (a fixture with an unregistered call).
#[test]
fn new_call_site_fails_gate() {
    let clean =
        fixture("async fn a() { let _ = TcpStream::connect(\"example.com:443\").await; }\n");
    let Some(output) = gate(clean.path()) else {
        return;
    };
    assert!(
        output.status.success(),
        "clean fixture failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let cases: &[(&str, &str)] = &[
        (
            "an unregistered listener",
            "async fn a() { let _ = TcpStream::connect(\"x\").await; let _ = TcpListener::bind(\"0.0.0.0:1\").await; }\n",
        ),
        (
            "an unregistered relay client",
            "async fn a() { let _ = TcpStream::connect(\"x\").await; let _ = connect_async(\"ws://evil\").await; }\n",
        ),
        (
            "a second custom verifier",
            "async fn a() { let _ = TcpStream::connect(\"x\").await; }\nimpl ServerCertVerifier for Everything {}\n",
        ),
        (
            "a private TLS builder",
            "async fn a() { let _ = TcpStream::connect(\"x\").await; let _ = ClientConfig::builder(); }\n",
        ),
        ("a stale row (the call site is gone)", "fn a() {}\n"),
    ];
    for (what, source) in cases {
        let dir = fixture(source);
        let output = gate(dir.path()).unwrap();
        assert!(!output.status.success(), "{what} passed the gate");
    }

    // text in comments, strings and cfg(test) items is not a call site
    let quiet = fixture(
        "// TcpListener::bind in a comment\n\
         async fn a() { let _ = TcpStream::connect(\"x\").await; let _s = \"TcpListener::bind\"; }\n\
         #[cfg(test)]\nmod tests { async fn t() { let _ = TcpListener::bind(\"127.0.0.1:0\").await; } }\n",
    );
    let output = gate(quiet.path()).unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// CH-3: only the listeners named in the registry are plaintext-loopback listeners.
#[test]
fn loopback_exception_listed_only() {
    let Some(registry) = read_registry() else {
        return;
    };
    for line in registry.lines().filter(|l| l.starts_with("| ")) {
        let cells: Vec<&str> = line.trim_matches('|').split('|').map(str::trim).collect();
        if cells.len() >= 8 && cells[4].contains("TcpListener::bind") {
            assert!(
                matches!(cells[1], "L-TCP" | "T"),
                "listener {} has class {}",
                cells[0],
                cells[1]
            );
        }
    }
}

fn read_registry() -> Option<String> {
    let text = std::fs::read_to_string(repo_root().join("docs/security/channels.md")).ok();
    assert!(
        text.is_some() || !in_repository(),
        "docs/security/channels.md is missing"
    );
    text
}

/// The invariants of the fuzz target `channel_endpoint`, over deterministic mutations of
/// the matrix (the real fuzz target needs a nightly toolchain).
#[test]
fn endpoint_invariants_hold_on_mutations() {
    let mut seeds: Vec<String> = Vec::new();
    for text in PLAINTEXT_REFUSED
        .iter()
        .chain(PLAINTEXT_ALLOWED.iter().map(|(t, _)| t))
    {
        for scheme in ["ws", "wss", "http", "https"] {
            seeds.push(format!("{scheme}://{text}"));
        }
    }
    let alphabet: Vec<char> = "abcxyz0123456789.:[]@%/\\?#- \t_é".chars().collect();
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let mut accepted_plaintext = 0;
    for round in 0..40_000 {
        let seed = &seeds[(next() % seeds.len() as u64) as usize];
        let mut chars: Vec<char> = seed.chars().collect();
        for _ in 0..(1 + next() % 3) {
            let at = (next() % (chars.len() as u64 + 1)) as usize;
            match next() % 3 {
                0 if at < chars.len() => {
                    chars.remove(at);
                }
                1 => chars.insert(at, alphabet[(next() % alphabet.len() as u64) as usize]),
                _ if at < chars.len() => {
                    chars[at] = alphabet[(next() % alphabet.len() as u64) as usize];
                }
                _ => {}
            }
        }
        let text: String = chars.into_iter().collect();
        for pinned in [false, true] {
            if let Ok(endpoint) = EndpointPolicy::check_websocket(&text, pinned) {
                if !endpoint.is_tls() {
                    accepted_plaintext += 1;
                    assert!(endpoint.is_loopback(), "round {round}: {text:?}");
                    assert!(!pinned, "round {round}: {text:?}");
                }
                let again = EndpointPolicy::check_websocket(&endpoint.url(), pinned)
                    .unwrap_or_else(|e| {
                        panic!("round {round}: {text:?} -> {} -> {e}", endpoint.url())
                    });
                assert_eq!(again, endpoint, "round {round}: {text:?}");
            }
        }
    }
    assert!(
        accepted_plaintext > 0,
        "the mutations never reached the loopback exception"
    );
}
