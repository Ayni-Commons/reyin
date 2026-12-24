//! The plain HTTP client of the iOS and Android app, for a print server on the person's network.
//!
//! App Transport Security does not cover sockets the app opens itself, so Rust sets the limits:
//!
//! 1. the address is parsed once, and only plain `http` is accepted;
//! 2. the name is resolved once, and every address is judged by the workspace's one classifier
//!    ([`reyin_channel::destination::is_local_destination`]): loopback, private and link-local
//!    addresses pass, everything else (public, metadata, unspecified, multicast, shared
//!    carrier-grade space, gateway forms) is refused; on loopback only the printer ports
//!    ([`reyin_channel::destination::LOOPBACK_PRINTER_PORTS`]) pass, so a database or admin page on
//!    this device is never reached by typing 127.0.0.1 and its port;
//! 3. the stream is opened to a checked address and handed to the HTTP client, so nothing
//!    resolves the name again between the check and the connect;
//! 4. no redirect, cookie or credential is ever sent or followed, and the reply is bounded.
//!
//! A refusal is one fixed sentence, never the address.

use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt as _, Full};
use hyper::{Method, Request, header};
use hyper_util::rt::TokioIo;
use reyin_channel::destination::{LOOPBACK_PRINTER_PORTS, LocalKind, classify_local};

/// Why an address was not used: a name or number outside the person's network.
pub(crate) const NOT_LOCAL: &str = "Reyin only prints to a print server on this device or your own network. That address is somewhere else, so this copy was not sent.";
/// Why an https address was not used.
pub(crate) const PLAIN_ONLY: &str = "Print servers on a phone or tablet are reached over plain http on your own network, so this copy was not sent. Use an address that starts with http://.";
/// A port of this device that is not a printer port.
pub(crate) const PORT_NOT_ALLOWED: &str = "Reyin does not send to that port on this device, so this copy was not sent. Use a printer port, or the address of another computer.";
/// No connection was made, so the request never left this device.
pub(crate) const NOT_CONNECTED: &str =
    "Reyin could not connect to the print server, so this copy was not sent.";
/// The connection failed after the request may have left.
pub(crate) const LOST: &str = "The connection to the print server was lost before it answered.";
/// The server answered 403: it refused the request, whatever its reason (an origin check, a proxy,
/// a sign-in wall), so no cause is named.
pub(crate) const REFUSED: &str =
    "The print server refused this request, so this copy was not sent.";
/// The 403 that Reyin's own print server gives to an address that does not name its computer.
pub(crate) const REFUSED_ADDRESS: &str = "The print server refused this address, so this copy was not sent. A print server answers only requests that name its own computer; use the address of the computer that runs it.";
/// The server took too long.
pub(crate) const TOO_SLOW: &str = "The print server did not answer in time.";
/// The reply was longer than the limit.
pub(crate) const REPLY_TOO_LONG: &str = "The print server sent a reply that is too long.";

/// What a reply that is not a success is shown as. A 403 is a refusal: the request was turned
/// away, not acted on, so it is said in the app's words as "not sent". Only Reyin's own host
/// check is named as the cause, and only because its text says so; that text picks the advice
/// and is never the evidence for "not sent". Any other status keeps the server's words and is
/// never called "not sent", because a server that failed part way may have printed.
pub(crate) fn failed_reply(status: u16, text: &str) -> String {
    if status == 403 {
        let host_check = text.trim_start().starts_with("host not allowed");
        return if host_check { REFUSED_ADDRESS } else { REFUSED }.to_string();
    }
    format!("server replied {status}: {text}")
}

/// A checked place to connect.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Destination {
    /// The address the stream is opened to (already judged local).
    pub(crate) addr: SocketAddr,
    /// The `Host` header: the host and port as typed.
    pub(crate) authority: String,
    /// The path and query of the request line.
    pub(crate) path: String,
}

/// The address to connect to: the first of `found`, only when **every** address of the name is
/// local. A name that also answers with a public address is refused whole, so a changing answer
/// cannot send the label somewhere else. A loopback address passes only on a printer port, or on
/// any port when `any_loopback_port` is set (tests, whose servers use free ports).
pub(crate) fn first_local(found: &[SocketAddr], any_loopback_port: bool) -> Option<SocketAddr> {
    let local = |addr: &SocketAddr| match classify_local(addr.ip()) {
        Some(LocalKind::Loopback) => {
            any_loopback_port || LOOPBACK_PRINTER_PORTS.contains(&addr.port())
        }
        kind => kind.is_some(),
    };
    if found.iter().all(local) {
        found.first().copied()
    } else {
        None
    }
}

/// Why [`first_local`] refused these addresses.
fn refusal(found: &[SocketAddr]) -> &'static str {
    let this_device = |addr: &SocketAddr| classify_local(addr.ip()) == Some(LocalKind::Loopback);
    if !found.is_empty() && found.iter().all(this_device) {
        PORT_NOT_ALLOWED
    } else {
        NOT_LOCAL
    }
}

/// Splits an endpoint into where to connect and what to ask; resolves the name once.
/// Only tests call it directly: the request path goes through [`destination_on`].
#[cfg(test)]
pub(crate) async fn destination(endpoint: &str) -> Result<Destination, String> {
    destination_on(endpoint, false).await
}

async fn destination_on(endpoint: &str, any_loopback_port: bool) -> Result<Destination, String> {
    let url = url::Url::parse(endpoint).map_err(|_| NOT_CONNECTED.to_string())?;
    if url.scheme() != "http" {
        return Err(PLAIN_ONLY.to_string());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(NOT_CONNECTED.to_string());
    }
    let port = url.port().unwrap_or(80);
    let host = url.host_str().ok_or_else(|| NOT_CONNECTED.to_string())?;
    let found: Vec<SocketAddr> = match url.host() {
        Some(url::Host::Ipv4(ip)) => vec![SocketAddr::new(IpAddr::V4(ip), port)],
        Some(url::Host::Ipv6(ip)) => vec![SocketAddr::new(IpAddr::V6(ip), port)],
        _ => tokio::net::lookup_host((host, port))
            .await
            .map_err(|_| NOT_CONNECTED.to_string())?
            .collect(),
    };
    let addr = first_local(&found, any_loopback_port).ok_or_else(|| refusal(&found).to_string())?;
    // `host_str` keeps the brackets of an IPv6 literal, which a Host header needs.
    let authority = match url.port() {
        Some(p) => format!("{host}:{p}"),
        None => host.to_string(),
    };
    let mut path = url.path().to_string();
    if let Some(query) = url.query() {
        path.push('?');
        path.push_str(query);
    }
    Ok(Destination {
        addr,
        authority,
        path,
    })
}

/// The reply of one request.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Reply {
    pub(crate) status: u16,
    pub(crate) body: Vec<u8>,
}

/// One request to `endpoint` on a stream opened to a checked address. It answers within
/// `timeout` as a whole, reads at most `limit` bytes of reply, and never follows a redirect (the
/// caller sees the 3xx status).
pub(crate) async fn http(
    method: Method,
    endpoint: &str,
    content_type: Option<&str>,
    body: Bytes,
    limit: usize,
    timeout: Duration,
) -> Result<Reply, String> {
    request(method, endpoint, content_type, body, limit, timeout, false).await
}

async fn request(
    method: Method,
    endpoint: &str,
    content_type: Option<&str>,
    body: Bytes,
    limit: usize,
    timeout: Duration,
    any_loopback_port: bool,
) -> Result<Reply, String> {
    let run = async {
        let target = destination_on(endpoint, any_loopback_port).await?;
        let stream = tokio::net::TcpStream::connect(target.addr)
            .await
            .map_err(|_| NOT_CONNECTED.to_string())?;
        let (mut sender, connection) =
            hyper::client::conn::http1::handshake::<_, Full<Bytes>>(TokioIo::new(stream))
                .await
                .map_err(|_| NOT_CONNECTED.to_string())?;
        tokio::spawn(async move {
            let _ = connection.await;
        });
        let mut request = Request::builder()
            .method(method)
            .uri(target.path.as_str())
            .header(header::HOST, target.authority.as_str())
            .header(header::CONNECTION, "close");
        if let Some(kind) = content_type {
            request = request.header(header::CONTENT_TYPE, kind);
        }
        let request = request
            .body(Full::new(body))
            .map_err(|_| NOT_CONNECTED.to_string())?;
        let mut response = sender
            .send_request(request)
            .await
            .map_err(|_| LOST.to_string())?;
        let status = response.status().as_u16();
        let mut bytes: Vec<u8> = Vec::new();
        while let Some(frame) = response.frame().await {
            let frame = frame.map_err(|_| "reply interrupted".to_string())?;
            if let Some(data) = frame.data_ref() {
                if bytes.len() + data.len() > limit {
                    return Err(REPLY_TOO_LONG.to_string());
                }
                bytes.extend_from_slice(data);
            }
        }
        Ok(Reply {
            status,
            body: bytes,
        })
    };
    match tokio::time::timeout(timeout, run).await {
        Ok(result) => result,
        Err(_) => Err(TOO_SLOW.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpListener;

    /// `http` with any loopback port allowed: the test servers listen on free ports.
    async fn test_http(
        method: Method,
        endpoint: &str,
        content_type: Option<&str>,
        body: Bytes,
        limit: usize,
        timeout: Duration,
    ) -> Result<Reply, String> {
        request(method, endpoint, content_type, body, limit, timeout, true).await
    }

    fn sa(text: &str) -> SocketAddr {
        text.parse().expect("socket address")
    }

    #[test]
    fn only_local_addresses_are_judged_connectable() {
        assert_eq!(first_local(&[sa("8.8.8.8:80")], false), None);
        assert_eq!(first_local(&[sa("100.64.0.1:80")], false), None);
        assert_eq!(first_local(&[sa("169.254.169.254:80")], false), None);
        assert_eq!(first_local(&[sa("0.0.0.0:80")], false), None);
        assert_eq!(first_local(&[sa("[64:ff9b::a00:1]:80")], false), None);
        // A name that also lists a public address is refused whole, in either order.
        assert_eq!(
            first_local(&[sa("8.8.8.8:80"), sa("192.168.1.9:80")], false),
            None
        );
        assert_eq!(
            first_local(&[sa("192.168.1.9:80"), sa("8.8.8.8:80")], false),
            None
        );
        assert_eq!(first_local(&[], false), None);
        assert_eq!(
            first_local(&[sa("192.168.1.9:80"), sa("[::1]:9100")], false),
            Some(sa("192.168.1.9:80"))
        );
        assert_eq!(
            first_local(&[sa("[::1]:9100")], false),
            Some(sa("[::1]:9100"))
        );
        assert_eq!(
            first_local(&[sa("10.1.2.3:9")], false),
            Some(sa("10.1.2.3:9"))
        );
    }

    #[test]
    fn a_name_with_a_local_and_a_refused_loopback_address_is_refused_whole() {
        let lan = sa("192.168.1.9:8080");
        let bad = sa("127.0.0.1:5432");
        assert_eq!(first_local(&[lan, bad], false), None);
        assert_eq!(first_local(&[bad, lan], false), None);
        assert_eq!(first_local(&[lan, sa("127.0.0.1:9100")], false), Some(lan));
    }

    #[test]
    fn loopback_passes_only_on_a_printer_port() {
        for port in [9100, 9109, 515, 631] {
            let addr = sa(&format!("127.0.0.1:{port}"));
            assert_eq!(first_local(&[addr], false), Some(addr), "{port}");
        }
        for text in [
            "127.0.0.1:80",
            "127.0.0.1:5432",
            "[::1]:8080",
            "127.0.0.1:9110",
        ] {
            assert_eq!(first_local(&[sa(text)], false), None, "{text}");
            assert_eq!(first_local(&[sa(text)], true), Some(sa(text)), "{text}");
        }
        // A private address is not limited to printer ports.
        assert_eq!(
            first_local(&[sa("192.168.1.9:8080")], false),
            Some(sa("192.168.1.9:8080"))
        );
    }

    #[test]
    fn a_403_is_a_refusal_and_names_the_address_only_for_the_host_check() {
        // reyin-server's host check says so in its text: only that case names the address.
        let host = failed_reply(403, "host not allowed\n");
        assert_eq!(host, REFUSED_ADDRESS);
        assert!(host.contains("its own computer"), "{host}");
        assert!(!host.contains("host not allowed"), "{host}");
        // Any other 403 (origin check, a proxy, a sign-in wall) is a refusal with no guessed cause.
        for text in ["origin not allowed\n", "", "<html>Forbidden</html>"] {
            let said = failed_reply(403, text);
            assert_eq!(said, REFUSED, "{text}");
            assert!(!said.contains("own computer"), "{said}");
            assert!(!said.contains("address"), "{said}");
        }
        for said in [host, REFUSED.to_string()] {
            assert!(said.contains("this copy was not sent"), "{said}");
        }
        assert_eq!(failed_reply(500, "boom"), "server replied 500: boom");
        assert_eq!(failed_reply(404, "no"), "server replied 404: no");
    }

    #[tokio::test]
    async fn a_public_or_encrypted_address_is_refused_before_any_connection() {
        let public = destination("http://8.8.8.8:80/print").await;
        assert_eq!(public, Err(NOT_LOCAL.to_string()));
        let tls = destination("https://127.0.0.1/print").await;
        assert_eq!(tls, Err(PLAIN_ONLY.to_string()));
        let user = destination("http://user:pw@127.0.0.1/print").await;
        assert!(user.is_err());
        // The refusal never contains the address.
        assert!(!NOT_LOCAL.contains("8.8.8.8"));
    }

    #[tokio::test]
    async fn the_destination_keeps_host_port_path_and_query() {
        let d = destination("http://127.0.0.1:9100/print?x=1")
            .await
            .expect("local");
        assert_eq!(d.addr, sa("127.0.0.1:9100"));
        assert_eq!(d.authority, "127.0.0.1:9100");
        assert_eq!(d.path, "/print?x=1");
        let d6 = destination("http://[::1]:9100/printers")
            .await
            .expect("local");
        assert_eq!(d6.authority, "[::1]:9100");
    }

    /// A one-shot server that records the request it got and answers `reply`.
    async fn serve(reply: &'static [u8]) -> (u16, tokio::task::JoinHandle<Vec<u8>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let task = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("accept");
            let mut got = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                let n = stream.read(&mut chunk).await.expect("read");
                got.extend_from_slice(&chunk[..n]);
                if n == 0 || request_complete(&got) {
                    break;
                }
            }
            let _ = stream.write_all(reply).await;
            let _ = stream.shutdown().await;
            got
        });
        (port, task)
    }

    fn request_complete(got: &[u8]) -> bool {
        let Some(end) = got.windows(4).position(|w| w == b"\r\n\r\n") else {
            return false;
        };
        let head = String::from_utf8_lossy(&got[..end]).to_ascii_lowercase();
        let length = head
            .lines()
            .find_map(|l| l.strip_prefix("content-length: "))
            .and_then(|v| v.trim().parse::<usize>().ok())
            .unwrap_or(0);
        got.len() >= end + 4 + length
    }

    #[tokio::test]
    async fn a_post_sends_the_png_with_its_type_and_reads_the_reply() {
        let (port, server) = serve(b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nCompleted").await;
        let png = Bytes::from_static(&[0x89, b'P', b'N', b'G', 1, 2, 3]);
        let reply = test_http(
            Method::POST,
            &format!("http://127.0.0.1:{port}/print"),
            Some("image/png"),
            png.clone(),
            1024,
            Duration::from_secs(5),
        )
        .await
        .expect("a reply");
        assert_eq!(
            reply,
            Reply {
                status: 200,
                body: b"Completed".to_vec()
            }
        );
        let got = server.await.expect("server");
        let text = String::from_utf8_lossy(&got).to_ascii_lowercase();
        assert!(text.starts_with("post /print http/1.1"), "{text}");
        assert!(text.contains(&format!("host: 127.0.0.1:{port}")));
        assert!(text.contains("content-type: image/png"));
        assert!(got.ends_with(&png));
        // No cookie, credential or referrer is ever sent.
        for header in ["cookie:", "authorization:", "referer:"] {
            assert!(!text.contains(header), "{header}");
        }
    }

    #[tokio::test]
    async fn a_redirect_is_not_followed() {
        let (port, _server) =
            serve(b"HTTP/1.1 302 Found\r\nLocation: http://8.8.8.8/\r\nContent-Length: 0\r\n\r\n")
                .await;
        let reply = test_http(
            Method::GET,
            &format!("http://127.0.0.1:{port}/printers"),
            None,
            Bytes::new(),
            1024,
            Duration::from_secs(5),
        )
        .await
        .expect("the 302 itself");
        assert_eq!(reply.status, 302);
    }

    #[tokio::test]
    async fn a_reply_over_the_limit_is_an_error() {
        let (port, _server) =
            serve(b"HTTP/1.1 200 OK\r\nContent-Length: 20\r\n\r\n01234567890123456789").await;
        let error = test_http(
            Method::GET,
            &format!("http://127.0.0.1:{port}/printers"),
            None,
            Bytes::new(),
            10,
            Duration::from_secs(5),
        )
        .await
        .expect_err("too long");
        assert_eq!(error, REPLY_TOO_LONG);
    }

    #[tokio::test]
    async fn a_silent_server_times_out_and_a_closed_port_is_unreachable() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let silent = test_http(
            Method::GET,
            &format!("http://127.0.0.1:{port}/printers"),
            None,
            Bytes::new(),
            1024,
            Duration::from_millis(150),
        )
        .await;
        assert_eq!(silent, Err(TOO_SLOW.to_string()));
        drop(listener);
        let closed = test_http(
            Method::GET,
            &format!("http://127.0.0.1:{port}/printers"),
            None,
            Bytes::new(),
            1024,
            Duration::from_secs(2),
        )
        .await;
        assert_eq!(closed, Err(NOT_CONNECTED.to_string()));
    }
}
