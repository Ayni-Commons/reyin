//! Headless server: print a rendered label on the fake, from a file argument
//! or over a minimal HTTP endpoint (POST /print with the PNG bytes as the body).
#![forbid(unsafe_code)]

use std::convert::Infallible;
use std::net::SocketAddr;
use std::process::ExitCode;
use std::sync::Arc;

use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use reyin_channel::EndpointPolicy;
use tokio::net::TcpListener;

/// Largest accepted label PNG body.
const MAX_BODY: usize = 8 * 1024 * 1024;

/// Print one rendered label and format the outcome.
fn print_label(png: &[u8]) -> Result<String, String> {
    reyin_fake::print_to_fake(png)
        .map(|state| format!("{state:?}"))
        .map_err(|error| error.to_string())
}

/// CORS headers for a response, or `None` when CORS is off or the request's
/// `Origin` is not the one allowed. CORS is opt-in (`--allow-origin`).
fn cors_origin(allowed: Option<&str>, request_origin: Option<&str>) -> Option<String> {
    match (allowed, request_origin) {
        (Some("*"), _) => Some("*".to_string()),
        (Some(allowed), Some(origin)) if allowed == origin => Some(origin.to_string()),
        _ => None,
    }
}

/// Parse the optional `--allow-origin ORIGIN` after `--serve ADDR`.
fn parse_allow_origin(rest: &[String]) -> Result<Option<Arc<str>>, String> {
    match rest {
        [] => Ok(None),
        [flag, origin] if flag == "--allow-origin" => {
            let valid = origin == "*"
                || ((origin.starts_with("http://") || origin.starts_with("https://"))
                    && !origin
                        .trim_start_matches("https://")
                        .trim_start_matches("http://")
                        .contains('/')
                    && !origin.contains(char::is_whitespace));
            if valid {
                Ok(Some(Arc::from(origin.as_str())))
            } else {
                Err(format!(
                    "--allow-origin needs '*' or scheme://host[:port] (no path), got '{origin}'"
                ))
            }
        }
        _ => Err("usage: reyin-server --serve ADDR [--allow-origin ORIGIN]".to_string()),
    }
}

async fn handle(
    req: Request<Incoming>,
    allowed: Option<Arc<str>>,
) -> Result<Response<Full<Bytes>>, Infallible> {
    let origin = req
        .headers()
        .get(hyper::header::ORIGIN)
        // A present but unparseable Origin is treated as foreign, not absent.
        .map(|v| v.to_str().unwrap_or("<invalid>").to_owned());
    let cors = cors_origin(allowed.as_deref(), origin.as_deref());
    // A browser always sends `Origin` on a cross-site POST, and CORS alone does
    // not stop the request from being acted on (`no-cors`, DNS rebinding), so
    // refuse any request whose origin is present but not allowed. Clients that
    // send no `Origin` (curl, the CLI) are unaffected.
    if origin.is_some() && cors.is_none() {
        return Ok(reply(StatusCode::FORBIDDEN, "origin not allowed\n"));
    }
    let mut resp = route(req).await;
    if let Some(value) = cors {
        let headers = resp.headers_mut();
        if let Ok(v) = value.parse() {
            headers.insert(hyper::header::ACCESS_CONTROL_ALLOW_ORIGIN, v);
        }
        headers.insert(
            hyper::header::ACCESS_CONTROL_ALLOW_METHODS,
            "POST, OPTIONS".parse().expect("static header"),
        );
        headers.insert(
            hyper::header::ACCESS_CONTROL_ALLOW_HEADERS,
            "content-type".parse().expect("static header"),
        );
        headers.insert(
            hyper::header::VARY,
            "origin".parse().expect("static header"),
        );
    }
    Ok(resp)
}

/// Build a plain-text reply.
fn reply(status: StatusCode, body: impl Into<Bytes>) -> Response<Full<Bytes>> {
    let mut resp = Response::new(Full::new(body.into()));
    *resp.status_mut() = status;
    resp
}

async fn route(req: Request<Incoming>) -> Response<Full<Bytes>> {
    if req.method() == Method::OPTIONS {
        return reply(StatusCode::NO_CONTENT, Bytes::new());
    }
    if req.method() == Method::POST && req.uri().path() == "/print" {
        let declared = req
            .headers()
            .get(hyper::header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<usize>().ok());
        if declared.is_some_and(|n| n > MAX_BODY) {
            return reply(StatusCode::PAYLOAD_TOO_LARGE, "body too large\n");
        }
        return match Limited::new(req.into_body(), MAX_BODY).collect().await {
            Ok(collected) => match print_label(&collected.to_bytes()) {
                Ok(state) => reply(StatusCode::OK, state),
                Err(error) => reply(StatusCode::UNPROCESSABLE_ENTITY, error),
            },
            Err(error) if error.downcast_ref::<LengthLimitError>().is_some() => {
                reply(StatusCode::PAYLOAD_TOO_LARGE, "body too large\n")
            }
            Err(error) => reply(StatusCode::BAD_REQUEST, format!("read body: {error}")),
        };
    }
    reply(StatusCode::NOT_FOUND, "POST /print\n")
}

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    if args.len() >= 3 && args[1] == "--serve" {
        let allowed = match parse_allow_origin(&args[3..]) {
            Ok(allowed) => allowed,
            Err(error) => {
                eprintln!("reyin-server: {error}");
                return ExitCode::from(2);
            }
        };
        if allowed.as_deref() == Some("*") {
            eprintln!(
                "reyin-server: WARNING: --allow-origin '*' lets any web page use this printer"
            );
        }
        // the shared listener check (CH-11, SRV-1): the demo speaks plaintext
        // HTTP and offers no TLS, so only a literal loopback address passes. A name is
        // never resolved to decide; a refusal happens before any socket is bound.
        let addr: SocketAddr = match EndpointPolicy::check_bind_text(&args[2], false) {
            Ok(addr) => addr,
            Err(error) => {
                eprintln!(
                    "reyin-server: bad --serve address: {}: {error}",
                    error.code()
                );
                return ExitCode::from(2);
            }
        };
        let listener = match TcpListener::bind(addr).await {
            Ok(listener) => listener,
            Err(error) => {
                eprintln!("reyin-server: bind {addr}: {error}");
                return ExitCode::from(1);
            }
        };
        eprintln!("reyin-server: serving /print on {addr}");
        loop {
            match listener.accept().await {
                Ok((stream, _)) => {
                    let allowed = allowed.clone();
                    tokio::spawn(async move {
                        let io = TokioIo::new(stream);
                        if let Err(error) = http1::Builder::new()
                            .serve_connection(
                                io,
                                service_fn(move |req| handle(req, allowed.clone())),
                            )
                            .await
                        {
                            eprintln!("reyin-server: connection error: {error}");
                        }
                    });
                }
                Err(error) => eprintln!("reyin-server: accept error: {error}"),
            }
        }
    }

    let Some(path) = args.get(1) else {
        eprintln!(
            "usage: reyin-server <label.png> | reyin-server --serve ADDR [--allow-origin ORIGIN]"
        );
        return ExitCode::from(2);
    };
    let png = match std::fs::read(path) {
        Ok(png) => png,
        Err(error) => {
            eprintln!("reyin-server: cannot read {path}: {error}");
            return ExitCode::from(1);
        }
    };
    match print_label(&png) {
        Ok(state) => {
            println!("job state: {state}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("reyin-server: print failed: {error}");
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::cors_origin;

    #[test]
    fn cors_is_off_by_default() {
        assert_eq!(cors_origin(None, Some("http://localhost:8080")), None);
    }

    #[test]
    fn cors_allows_only_the_named_origin() {
        let allowed = Some("http://localhost:8080");
        assert_eq!(
            cors_origin(allowed, Some("http://localhost:8080")).as_deref(),
            Some("http://localhost:8080")
        );
        assert_eq!(cors_origin(allowed, Some("http://evil.example")), None);
        assert_eq!(cors_origin(allowed, None), None);
    }

    #[test]
    fn cors_wildcard_is_explicit() {
        assert_eq!(cors_origin(Some("*"), None).as_deref(), Some("*"));
    }

    fn args(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn allow_origin_parsing_is_strict() {
        assert_eq!(super::parse_allow_origin(&[]), Ok(None));
        assert_eq!(
            super::parse_allow_origin(&args(&["--allow-origin", "http://localhost:8080"]))
                .unwrap()
                .as_deref(),
            Some("http://localhost:8080")
        );
        for bad in [
            args(&["--allow-origin"]),
            args(&["--allow-origins", "http://x"]),
            args(&["--allow-origin", "http://x/"]),
            args(&["--allow-origin", "https://x/path"]),
            args(&["--allow-origin", "localhost"]),
            args(&["--allow-origin", "http://x", "extra"]),
        ] {
            assert!(super::parse_allow_origin(&bad).is_err(), "{bad:?}");
        }
    }

    async fn roundtrip(allowed: Option<&str>, request: &str) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let allowed: Option<std::sync::Arc<str>> = allowed.map(std::sync::Arc::from);
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let _ = hyper::server::conn::http1::Builder::new()
                .serve_connection(
                    hyper_util::rt::TokioIo::new(stream),
                    hyper::service::service_fn(move |r| super::handle(r, allowed.clone())),
                )
                .await;
        });
        let mut client = tokio::net::TcpStream::connect(addr).await.unwrap();
        client.write_all(request.as_bytes()).await.unwrap();
        let mut out = String::new();
        let mut buf = vec![0u8; 4096];
        while let Ok(n) = client.read(&mut buf).await {
            if n == 0 {
                break;
            }
            out.push_str(&String::from_utf8_lossy(&buf[..n]));
        }
        out
    }

    const BASE: &str = "Host: x\r\nConnection: close\r\n";

    #[tokio::test]
    async fn foreign_origin_is_refused_and_not_printed() {
        let req = format!(
            "POST /print HTTP/1.1\r\n{BASE}Origin: http://evil.example\r\nContent-Length: 3\r\n\r\nabc"
        );
        let out = roundtrip(Some("http://localhost:8080"), &req).await;
        assert!(out.starts_with("HTTP/1.1 403"), "{out}");
        let out = roundtrip(None, &req).await;
        assert!(out.starts_with("HTTP/1.1 403"), "{out}");
    }

    #[tokio::test]
    async fn preflight_and_originless_requests_work() {
        let pre = format!("OPTIONS /print HTTP/1.1\r\n{BASE}Origin: http://localhost:8080\r\n\r\n");
        let out = roundtrip(Some("http://localhost:8080"), &pre)
            .await
            .to_lowercase();
        assert!(out.starts_with("http/1.1 204"), "{out}");
        assert!(
            out.contains("access-control-allow-origin: http://localhost:8080"),
            "{out}"
        );
        let post = format!("POST /print HTTP/1.1\r\n{BASE}Content-Length: 3\r\n\r\nabc");
        let out = roundtrip(None, &post).await;
        assert!(!out.starts_with("HTTP/1.1 403"), "{out}");
    }

    #[tokio::test]
    async fn oversized_body_is_refused() {
        let big = super::MAX_BODY + 1;
        let req = format!("POST /print HTTP/1.1\r\n{BASE}Content-Length: {big}\r\n\r\n");
        // Send the headers only; the limit trips on the declared length.
        let out = roundtrip(None, &req).await;
        assert!(out.starts_with("HTTP/1.1 413"), "{out}");
    }
}
