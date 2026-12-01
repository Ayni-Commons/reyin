// SPDX-FileCopyrightText: 2026 Fernando Sanjar Mazzilli
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The fake platform: a TLS 1.3 server on loopback standing in for a shop or a chat service,
//! with a stub resolver that answers loopback. The daemon reaches it only through the
//! documented test seam (`reyind::pollers::Seams`): trust of the test certificate and the stub
//! resolver; the policy the daemon builds is asserted before the loopback exception is added.

use std::net::IpAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use reyin_hooks::client::{GuardedClient, RedirectPolicy};
use reyin_hooks::egress::{AllowEntry, Resolver};
use reyind::pollers::Seams;
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;

/// Answers request `index` (its head and body as text) with the bytes of a response.
pub type Handler = Arc<dyn Fn(usize, &str) -> Vec<u8> + Send + Sync>;

pub struct Platform {
    pub port: u16,
    requests: Arc<Mutex<Vec<String>>>,
    count: Arc<AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Platform {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Platform {
    pub fn count(&self) -> usize {
        self.count.load(Ordering::SeqCst)
    }
    pub fn head(&self, i: usize) -> String {
        let all = self.requests.lock().unwrap()[i].clone();
        all.split("\r\n\r\n").next().unwrap_or("").to_owned()
    }
    pub fn body(&self, i: usize) -> String {
        let all = self.requests.lock().unwrap()[i].clone();
        all.split_once("\r\n\r\n")
            .map(|x| x.1.to_owned())
            .unwrap_or_default()
    }
    pub fn target(&self, i: usize) -> String {
        self.head(i).split_whitespace().nth(1).unwrap().to_owned()
    }
}

pub fn reply(status: &str, headers: &[(&str, &str)], body: &[u8]) -> Vec<u8> {
    let mut out = format!("HTTP/1.1 {status}\r\nConnection: close\r\n");
    for (n, v) in headers {
        out.push_str(&format!("{n}: {v}\r\n"));
    }
    out.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
    let mut b = out.into_bytes();
    b.extend_from_slice(body);
    b
}

pub fn json_ok(body: &str) -> Vec<u8> {
    reply(
        "200 OK",
        &[("Content-Type", "application/json")],
        body.as_bytes(),
    )
}

/// A platform that accepts only `token` in the Shopify credential header and lists `body`.
pub fn lists_with(token: &'static str, body: String) -> Handler {
    Arc::new(move |_, head: &str| {
        let ok = head.to_ascii_lowercase().contains(&format!(
            "x-shopify-access-token: {}",
            token.to_ascii_lowercase()
        ));
        if ok {
            json_ok(&body)
        } else {
            reply("401 Unauthorized", &[], b"")
        }
    })
}

pub fn orders_list(orders: &[String]) -> String {
    format!(r#"{{"orders":[{}]}}"#, orders.join(","))
}

/// A platform that answers with a JSON body that holds everything it was sent.
pub fn echo() -> Handler {
    Arc::new(|_, req: &str| json_ok(&serde_json::json!({"ok": true, "echo": req}).to_string()))
}

pub async fn serve(cert: &rcgen::CertifiedKey, handler: Handler) -> Platform {
    let config = reyin_channel::tls::server_config(
        vec![cert.cert.der().clone()],
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(cert.key_pair.serialize_der())),
    )
    .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let count = Arc::new(AtomicUsize::new(0));
    let (r2, c2) = (requests.clone(), count.clone());
    let task = tokio::spawn(async move {
        let acceptor = TlsAcceptor::from(config);
        loop {
            let Ok((tcp, _)) = listener.accept().await else {
                return;
            };
            let (acceptor, handler, requests, count) =
                (acceptor.clone(), handler.clone(), r2.clone(), c2.clone());
            tokio::spawn(async move {
                let Ok(mut tls) = acceptor.accept(tcp).await else {
                    return;
                };
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    let Ok(n) = tls.read(&mut chunk).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&buf[..end]).to_ascii_lowercase();
                        let want: usize = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:"))
                            .and_then(|v| v.trim().parse().ok())
                            .unwrap_or(0);
                        if buf.len() >= end + 4 + want {
                            break;
                        }
                    }
                }
                let text = String::from_utf8_lossy(&buf).to_string();
                let index = {
                    let mut h = requests.lock().unwrap();
                    h.push(text.clone());
                    h.len() - 1
                };
                let out = handler(index, &text);
                count.fetch_add(1, Ordering::SeqCst);
                let _ = tls.write_all(&out).await;
                let _ = tls.shutdown().await;
            });
        }
    });
    Platform {
        port,
        requests,
        count,
        task,
    }
}

/// Every host name resolves to loopback (the egress guard still vets the address against the
/// connection's local exception, which only the test seam adds).
struct Stub;
impl Resolver for Stub {
    fn resolve<'a>(
        &'a self,
        _host: &'a str,
    ) -> reyin_flow::BoxFuture<'a, std::io::Result<Vec<IpAddr>>> {
        Box::pin(async { Ok(vec!["127.0.0.1".parse().unwrap()]) })
    }
}

/// The seams of a start: the fake platform's certificate and port.
pub fn seams(cert: &rcgen::CertifiedKey, port: u16) -> Seams {
    let der = cert.cert.der().clone();
    let mut s = Seams::default();
    s.port = Some(port);
    s.client = Some(Box::new(move |mut policy, c| {
        // What the daemon builds, before the loopback exception below: no global allow list,
        // and for every connection no local exception, no redirect and only its own host.
        assert!(policy.global_allow.is_empty(), "no global allow list");
        for built in &policy.connections {
            assert!(built.local_exceptions.is_empty(), "no local exception");
            assert_eq!(built.redirects, RedirectPolicy::Off);
            assert_eq!(built.allow.len(), 1, "exactly one allow entry");
            let host = built.allow[0].clone();
            let ok = [crate::HOST, crate::CHAT_HOST]
                .iter()
                .any(|h| AllowEntry::host(h).unwrap().with_ports(&[port]).unwrap() == host);
            assert!(ok, "the allow entry is a bound host");
        }
        for conn in &mut policy.connections {
            conn.local_exceptions = vec!["127.0.0.0/16".parse().unwrap()];
        }
        GuardedClient::with_test_roots(policy, c, Arc::new(Stub), vec![der]).map_err(Box::new)
    }));
    s
}
