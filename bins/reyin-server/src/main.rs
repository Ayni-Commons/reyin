//! Headless server: print a rendered label on the fake, from a file argument
//! or over a minimal HTTP endpoint (POST /print with the PNG bytes as the body;
//! GET /printers lists the simulated printers by name). With `--dump DIR` every
//! printed page is also written to DIR as a PNG, with the simulated printer's
//! timeline: the virtual-printer harness's output, never read back. `--dump` is refused
//! together with `--allow-origin '*'` (any web page could then fill the disk), and one run
//! writes at most `reyin_sim::dump::MAX_DUMP_FILES` files and `MAX_DUMP_BYTES` bytes.
#![forbid(unsafe_code)]

use reyin_sim::dump::{DumpBudget, DumpError};
use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use reyin_channel::EndpointPolicy;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use tokio::sync::Semaphore;

/// Largest accepted label PNG body.
const MAX_BODY: usize = 8 * 1024 * 1024;

/// Largest request body read for `GET /printers`, which needs none.
const MAX_LIST_BODY: usize = 1024;

/// Connections served at once; one more is refused with 503 at once, so a flood of connections cannot exhaust the server.
const MAX_CONNECTIONS: usize = 64;

/// How long a client may take to send a request's headers, and so how long an idle
/// keep-alive connection may stay open.
const HEADER_TIMEOUT: Duration = Duration::from_secs(10);

/// How long a client may take to send a request body in full (a slow-body client gets 408).
const BODY_TIMEOUT: Duration = Duration::from_secs(30);

/// The limits that keep one local process from tying the demo server up.
#[derive(Clone, Copy, Debug)]
struct Limits {
    max_connections: usize,
    header_timeout: Duration,
    body_timeout: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_connections: MAX_CONNECTIONS,
            header_timeout: HEADER_TIMEOUT,
            body_timeout: BODY_TIMEOUT,
        }
    }
}

/// The JSON body of `GET /printers`: `{"printers":[{"name":"..."}]}`, the fixed
/// names of the simulated printers (`reyin_fake`), no host data and no paths.
/// `POST /print` always prints on the first one.
fn printers_json() -> String {
    let printers: Vec<serde_json::Value> = reyin_fake::list_fake_printers()
        .into_iter()
        .map(|name| serde_json::json!({ "name": name }))
        .collect();
    serde_json::json!({ "printers": printers }).to_string()
}

/// Where printed pages go (`--dump`) and what the run may still write there.
#[derive(Debug)]
struct DumpTarget {
    directory: Box<Path>,
    budget: DumpBudget,
}

/// Print one rendered label and format the outcome. With a dump directory the printed
/// pages are written to it as `job-<id>-NNNNNN.png` and the printer's timeline as
/// `job-<id>.timeline.log` (the job id is a ULID, so the names sort by time and never clash).
/// The reply never depends on the dump: a failed or skipped copy is reported on the console.
fn print_label(png: &[u8], dump: Option<&DumpTarget>) -> Result<String, String> {
    let Some(target) = dump else {
        return reyin_fake::print_to_fake(png)
            .map(|state| format!("{state:?}"))
            .map_err(|error| error.to_string());
    };
    let print = reyin_fake::print_to_fake_captured(png).map_err(|error| error.to_string())?;
    match dump_print(&print, target) {
        Ok(written) => eprintln!(
            "reyin-server: job {} {:?}: {written} page(s) written to {}",
            print.job,
            print.state,
            target.directory.display()
        ),
        // Reported once per run; later jobs are printed and not written, silently.
        Err(DumpError::LimitReached { first: false }) => {}
        // The label was printed; only the copy failed. Say so on the console, not to the page.
        Err(error) => eprintln!("reyin-server: job {}: dump failed: {error}", print.job),
    }
    Ok(format!("{:?}", print.state))
}

/// Write one print's pages and timeline; returns how many pages were written.
fn dump_print(print: &reyin_fake::FakePrint, target: &DumpTarget) -> Result<usize, DumpError> {
    let prefix = format!("job-{}", print.job);
    let written =
        reyin_sim::dump::write_pages(&print.pages, &target.directory, &prefix, 0, &target.budget)?;
    reyin_sim::dump::write_timeline_events(
        &print.timeline,
        &target.directory,
        &format!("{prefix}.timeline.log"),
        Some(&target.budget),
    )?;
    Ok(written.len())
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

/// Whether a `Host` header names this computer: `localhost` or a loopback address literal, with
/// or without a port. The server binds only loopback (`EndpointPolicy::check_bind_text`), so a
/// request for any other name reached it through DNS rebinding (a name that first resolved to the
/// attacker and now resolves to 127.0.0.1) and carries no `Origin` header when the page is
/// same-origin. A missing `Host` is refused too.
fn host_allowed(host: Option<&str>) -> bool {
    let Some(host) = host else {
        return false;
    };
    let name = if let Some(rest) = host.strip_prefix('[') {
        // `[::1]` or `[::1]:8632`
        match rest.split_once(']') {
            Some((inside, "")) => inside,
            Some((inside, after))
                if after.strip_prefix(':').is_some_and(|port| {
                    !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit())
                }) =>
            {
                inside
            }
            _ => return false,
        }
    } else {
        match host.rsplit_once(':') {
            Some((name, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => {
                name
            }
            Some(_) => return false,
            None => host,
        }
    };
    if name.eq_ignore_ascii_case("localhost") {
        return !host.starts_with('[');
    }
    // Only an address literal counts; a name that merely resolves to one does not.
    name.parse::<std::net::IpAddr>()
        .is_ok_and(|ip| ip.is_loopback() && (ip.is_ipv6() == host.starts_with('[')))
}

/// The options after `--serve ADDR`.
#[derive(Clone, Debug, Default)]
struct ServeOptions {
    /// The one origin CORS allows (`--allow-origin`), or `*`.
    allowed: Option<Arc<str>>,
    /// Where printed pages are written (`--dump`), shared by every connection of the run.
    dump: Option<Arc<DumpTarget>>,
    limits: Limits,
}

/// Check an `--allow-origin` value: `*` or `scheme://host[:port]` with no path.
fn parse_origin(origin: &str) -> Result<Arc<str>, String> {
    let valid = origin == "*"
        || ((origin.starts_with("http://") || origin.starts_with("https://"))
            && !origin
                .trim_start_matches("https://")
                .trim_start_matches("http://")
                .contains('/')
            && !origin.contains(char::is_whitespace));
    if valid {
        Ok(Arc::from(origin))
    } else {
        Err(format!(
            "--allow-origin needs '*' or scheme://host[:port] (no path), got '{origin}'"
        ))
    }
}

const SERVE_USAGE: &str = "usage: reyin-server --serve ADDR [--allow-origin ORIGIN] [--dump DIR]";

/// Parse the optional `--allow-origin ORIGIN` and `--dump DIR` after `--serve ADDR`, in
/// either order, each at most once.
fn parse_serve_options(rest: &[String]) -> Result<ServeOptions, String> {
    let mut options = ServeOptions::default();
    let mut rest = rest.iter();
    while let Some(flag) = rest.next() {
        let value = rest.next().ok_or_else(|| SERVE_USAGE.to_string())?;
        match flag.as_str() {
            "--allow-origin" if options.allowed.is_none() => {
                options.allowed = Some(parse_origin(value)?);
            }
            "--dump" if options.dump.is_none() && !value.is_empty() => {
                options.dump = Some(Arc::new(DumpTarget {
                    directory: Box::from(Path::new(value)),
                    budget: DumpBudget::default(),
                }));
            }
            _ => return Err(SERVE_USAGE.to_string()),
        }
    }
    if options.dump.is_some() && options.allowed.as_deref() == Some("*") {
        return Err(
            "--dump cannot be used with --allow-origin '*': any web page could write files; \
             name the editor's origin"
                .to_string(),
        );
    }
    Ok(options)
}

async fn handle(
    req: Request<Incoming>,
    options: ServeOptions,
) -> Result<Response<Full<Bytes>>, Infallible> {
    let allowed = options.allowed.clone();
    // Every route, `OPTIONS` included, answers only a request addressed to this computer.
    let host = req
        .headers()
        .get(hyper::header::HOST)
        .and_then(|v| v.to_str().ok());
    if !host_allowed(host) {
        return Ok(reply(StatusCode::FORBIDDEN, "host not allowed\n"));
    }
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
    let mut resp = route(req, options.dump.as_deref(), options.limits.body_timeout).await;
    if let Some(value) = cors {
        let headers = resp.headers_mut();
        if let Ok(v) = value.parse() {
            headers.insert(hyper::header::ACCESS_CONTROL_ALLOW_ORIGIN, v);
        }
        headers.insert(
            hyper::header::ACCESS_CONTROL_ALLOW_METHODS,
            "GET, POST, OPTIONS".parse().expect("static header"),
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

/// The body length a request declares, when it declares a readable one.
fn declared_length(req: &Request<Incoming>) -> Option<usize> {
    req.headers()
        .get(hyper::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<usize>().ok())
}

/// Read a request body of at most `max` bytes within `deadline`, or the reply that refuses it.
async fn read_body(
    req: Request<Incoming>,
    max: usize,
    deadline: Duration,
) -> Result<Bytes, Box<Response<Full<Bytes>>>> {
    if declared_length(&req).is_some_and(|n| n > max) {
        return Err(Box::new(reply(
            StatusCode::PAYLOAD_TOO_LARGE,
            "body too large\n",
        )));
    }
    let read = Limited::new(req.into_body(), max).collect();
    match tokio::time::timeout(deadline, read).await {
        Ok(Ok(collected)) => Ok(collected.to_bytes()),
        Ok(Err(error)) if error.downcast_ref::<LengthLimitError>().is_some() => Err(Box::new(
            reply(StatusCode::PAYLOAD_TOO_LARGE, "body too large\n"),
        )),
        Ok(Err(error)) => Err(Box::new(reply(
            StatusCode::BAD_REQUEST,
            format!("read body: {error}"),
        ))),
        Err(_) => Err(Box::new(reply(
            StatusCode::REQUEST_TIMEOUT,
            "body too slow\n",
        ))),
    }
}

async fn route(
    req: Request<Incoming>,
    dump: Option<&DumpTarget>,
    body_timeout: Duration,
) -> Response<Full<Bytes>> {
    if req.method() == Method::OPTIONS {
        return reply(StatusCode::NO_CONTENT, Bytes::new());
    }
    if req.method() == Method::GET && req.uri().path() == "/printers" {
        // The request needs no body; cap what is read from it all the same.
        return match read_body(req, MAX_LIST_BODY, body_timeout).await {
            Ok(_) => {
                let mut resp = reply(StatusCode::OK, printers_json());
                let headers = resp.headers_mut();
                headers.insert(
                    hyper::header::CONTENT_TYPE,
                    "application/json".parse().expect("static header"),
                );
                headers.insert(
                    hyper::header::CACHE_CONTROL,
                    "no-store".parse().expect("static header"),
                );
                headers.insert(
                    hyper::header::X_CONTENT_TYPE_OPTIONS,
                    "nosniff".parse().expect("static header"),
                );
                resp
            }
            Err(refusal) => *refusal,
        };
    }
    if req.method() == Method::POST && req.uri().path() == "/print" {
        return match read_body(req, MAX_BODY, body_timeout).await {
            Ok(png) => match print_label(&png, dump) {
                Ok(state) => reply(StatusCode::OK, state),
                Err(error) => reply(StatusCode::UNPROCESSABLE_ENTITY, error),
            },
            Err(refusal) => *refusal,
        };
    }
    reply(StatusCode::NOT_FOUND, "POST /print, GET /printers\n")
}

/// Serve connections on `listener` for ever. At most `max_connections` run at once: when
/// they are all taken a new one gets a 503 at once and is closed, so idle sockets cannot
/// starve the demo, and each connection must send its headers within `header_timeout`.
async fn serve(listener: TcpListener, options: ServeOptions) {
    let slots = Arc::new(Semaphore::new(options.limits.max_connections));
    loop {
        let stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            Err(error) => {
                eprintln!("reyin-server: accept error: {error}");
                // Out of descriptors (EMFILE) would otherwise spin.
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            }
        };
        let Ok(permit) = Arc::clone(&slots).try_acquire_owned() else {
            // Off the accept loop and bounded: a stuck client cannot hold the refusal up.
            tokio::spawn(async move {
                let mut stream = stream;
                let refuse = async {
                    stream
                        .write_all(b"HTTP/1.1 503 Service Unavailable\r\nConnection: close\r\nContent-Length: 0\r\n\r\n")
                        .await?;
                    // A clean close, so the client reads the 503 instead of a reset.
                    stream.shutdown().await
                };
                let _ = tokio::time::timeout(Duration::from_secs(1), refuse).await;
            });
            continue;
        };
        let options = options.clone();
        tokio::spawn(async move {
            let header_timeout = options.limits.header_timeout;
            let served = http1::Builder::new()
                .timer(TokioTimer::new())
                .header_read_timeout(header_timeout)
                .serve_connection(
                    TokioIo::new(stream),
                    service_fn(move |req| handle(req, options.clone())),
                )
                .await;
            if let Err(error) = served {
                eprintln!("reyin-server: connection error: {error}");
            }
            drop(permit);
        });
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    if args.len() >= 3 && args[1] == "--serve" {
        let options = match parse_serve_options(&args[3..]) {
            Ok(options) => options,
            Err(error) => {
                eprintln!("reyin-server: {error}");
                return ExitCode::from(2);
            }
        };
        if options.allowed.as_deref() == Some("*") {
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
        if let Some(target) = options.dump.as_deref() {
            let directory = &target.directory;
            if let Err(error) = reyin_sim::dump::create_directory(directory) {
                eprintln!(
                    "reyin-server: cannot create --dump {}: {error}",
                    directory.display()
                );
                return ExitCode::from(1);
            }
            eprintln!(
                "reyin-server: writing printed pages to {}",
                directory.display()
            );
        }
        let listener = match TcpListener::bind(addr).await {
            Ok(listener) => listener,
            Err(error) => {
                eprintln!("reyin-server: bind {addr}: {error}");
                return ExitCode::from(1);
            }
        };
        eprintln!("reyin-server: serving /print and /printers on {addr}");
        serve(listener, options).await;
        return ExitCode::SUCCESS;
    }

    let Some(path) = args.get(1) else {
        eprintln!(
            "usage: reyin-server <label.png> | reyin-server --serve ADDR [--allow-origin ORIGIN] [--dump DIR]"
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
    match print_label(&png, None) {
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
        let allowed = |rest: &[String]| super::parse_serve_options(rest).map(|o| o.allowed);
        assert_eq!(allowed(&[]), Ok(None));
        assert_eq!(
            allowed(&args(&["--allow-origin", "http://localhost:8080"]))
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
            args(&["--allow-origin", "http://x", "--allow-origin", "http://y"]),
        ] {
            assert!(super::parse_serve_options(&bad).is_err(), "{bad:?}");
        }
    }

    fn dump_dir(options: &super::ServeOptions) -> Option<&std::path::Path> {
        options.dump.as_deref().map(|target| &*target.directory)
    }

    #[test]
    fn dump_parsing_is_strict_and_combines_with_one_origin() {
        let options = super::parse_serve_options(&args(&["--dump", "out"])).unwrap();
        assert_eq!(dump_dir(&options), Some(std::path::Path::new("out")));
        let options =
            super::parse_serve_options(&args(&["--allow-origin", "http://x", "--dump", "d"]))
                .unwrap();
        assert_eq!(dump_dir(&options), Some(std::path::Path::new("d")));
        assert_eq!(options.allowed.as_deref(), Some("http://x"));
        for bad in [
            // Any web page could fill the disk.
            args(&["--dump", "d", "--allow-origin", "*"]),
            args(&["--allow-origin", "*", "--dump", "d"]),
            args(&["--dump"]),
            args(&["--dump", ""]),
            args(&["--dump", "a", "--dump", "b"]),
            args(&["--dump", "a", "extra"]),
        ] {
            assert!(super::parse_serve_options(&bad).is_err(), "{bad:?}");
        }
    }

    async fn roundtrip(allowed: Option<&str>, request: &str) -> String {
        roundtrip_with(allowed, None, request).await
    }

    async fn roundtrip_with(
        allowed: Option<&str>,
        dump: Option<&std::path::Path>,
        request: &str,
    ) -> String {
        roundtrip_bytes(allowed, dump.map(target), request.as_bytes()).await
    }

    /// A dump target with the default budget.
    fn target(directory: &std::path::Path) -> std::sync::Arc<super::DumpTarget> {
        target_with(directory, super::DumpBudget::default())
    }

    fn target_with(
        directory: &std::path::Path,
        budget: super::DumpBudget,
    ) -> std::sync::Arc<super::DumpTarget> {
        std::sync::Arc::new(super::DumpTarget {
            directory: Box::from(directory),
            budget,
        })
    }

    fn print_request(png: &[u8]) -> Vec<u8> {
        let mut request = format!(
            "POST /print HTTP/1.1\r\n{BASE}Content-Length: {}\r\n\r\n",
            png.len()
        )
        .into_bytes();
        request.extend_from_slice(png);
        request
    }

    const BASE: &str = "Host: 127.0.0.1:8632\r\nConnection: close\r\n";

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

    #[test]
    fn the_printer_list_is_the_fixed_fake_names_and_nothing_else() {
        let value: serde_json::Value = serde_json::from_str(&super::printers_json()).unwrap();
        assert_eq!(
            value,
            serde_json::json!({ "printers": [
                { "name": "Zebra ZD421" },
                { "name": "Zebra GK420d" },
                { "name": "Zebra ZT411" },
            ] })
        );
        let object = value.as_object().unwrap();
        assert_eq!(object.len(), 1, "only the list");
        for printer in object["printers"].as_array().unwrap() {
            assert_eq!(printer.as_object().unwrap().len(), 1, "only the name");
        }
    }

    /// The part of a raw reply after the blank line.
    fn body_of(reply: &str) -> &str {
        reply.split_once("\r\n\r\n").map_or("", |(_, body)| body)
    }

    #[tokio::test]
    async fn get_printers_lists_the_simulated_printers() {
        let req = format!("GET /printers HTTP/1.1\r\n{BASE}\r\n");
        let out = roundtrip(None, &req).await;
        let lower = out.to_lowercase();
        assert!(out.starts_with("HTTP/1.1 200"), "{out}");
        assert!(lower.contains("content-type: application/json"), "{out}");
        assert!(lower.contains("cache-control: no-store"), "{out}");
        assert!(lower.contains("x-content-type-options: nosniff"), "{out}");
        // No CORS headers when CORS is off.
        assert!(!lower.contains("access-control-"), "{out}");
        assert_eq!(body_of(&out), super::printers_json());
    }

    #[tokio::test]
    async fn get_printers_has_cors_only_for_the_allowed_origin() {
        let ok = format!("GET /printers HTTP/1.1\r\n{BASE}Origin: http://localhost:8080\r\n\r\n");
        let out = roundtrip(Some("http://localhost:8080"), &ok).await;
        let lower = out.to_lowercase();
        assert!(out.starts_with("HTTP/1.1 200"), "{out}");
        assert!(
            lower.contains("access-control-allow-origin: http://localhost:8080"),
            "{out}"
        );
        assert!(lower.contains("vary: origin"), "{out}");
        assert_eq!(body_of(&out), super::printers_json());

        // Wildcard is the explicit opt-in.
        let out = roundtrip(Some("*"), &ok).await.to_lowercase();
        assert!(out.contains("access-control-allow-origin: *"), "{out}");

        // A foreign origin, or any origin while CORS is off, is refused with no list.
        let foreign =
            format!("GET /printers HTTP/1.1\r\n{BASE}Origin: http://evil.example\r\n\r\n");
        for allowed in [Some("http://localhost:8080"), None] {
            let out = roundtrip(allowed, &foreign).await;
            assert!(out.starts_with("HTTP/1.1 403"), "{out}");
            assert!(!out.contains("Zebra"), "{out}");
            assert!(!out.to_lowercase().contains("access-control-"), "{out}");
        }
        let out = roundtrip(None, &ok).await;
        assert!(out.starts_with("HTTP/1.1 403"), "{out}");
    }

    #[tokio::test]
    async fn get_printers_preflight_is_the_same_as_for_print() {
        let pre =
            format!("OPTIONS /printers HTTP/1.1\r\n{BASE}Origin: http://localhost:8080\r\n\r\n");
        let out = roundtrip(Some("http://localhost:8080"), &pre)
            .await
            .to_lowercase();
        assert!(out.starts_with("http/1.1 204"), "{out}");
        assert!(
            out.contains("access-control-allow-methods: get, post, options"),
            "{out}"
        );
        assert!(
            out.contains("access-control-allow-headers: content-type"),
            "{out}"
        );
    }

    #[tokio::test]
    async fn get_printers_caps_the_request_body() {
        let big = super::MAX_LIST_BODY + 1;
        let req = format!("GET /printers HTTP/1.1\r\n{BASE}Content-Length: {big}\r\n\r\n");
        let out = roundtrip(None, &req).await;
        assert!(out.starts_with("HTTP/1.1 413"), "{out}");
        // A small body is read and ignored.
        let req = format!("GET /printers HTTP/1.1\r\n{BASE}Content-Length: 3\r\n\r\nabc");
        let out = roundtrip(None, &req).await;
        assert!(out.starts_with("HTTP/1.1 200"), "{out}");
    }

    #[tokio::test]
    async fn no_other_route_or_method_was_added() {
        for request in [
            format!("GET /print HTTP/1.1\r\n{BASE}\r\n"),
            format!("POST /printers HTTP/1.1\r\n{BASE}Content-Length: 0\r\n\r\n"),
            format!("GET /printers/ HTTP/1.1\r\n{BASE}\r\n"),
            format!("GET /printer HTTP/1.1\r\n{BASE}\r\n"),
            format!("GET / HTTP/1.1\r\n{BASE}\r\n"),
            format!("DELETE /printers HTTP/1.1\r\n{BASE}\r\n"),
        ] {
            let out = roundtrip(None, &request).await;
            assert!(out.starts_with("HTTP/1.1 404"), "{request}: {out}");
        }
    }

    #[tokio::test]
    async fn print_behaviour_is_unchanged() {
        // Bytes that are not a label still report the job state as plain text.
        let req = format!("POST /print HTTP/1.1\r\n{BASE}Content-Length: 3\r\n\r\nabc");
        let out = roundtrip(None, &req).await;
        assert!(out.starts_with("HTTP/1.1 200"), "{out}");
        assert_eq!(body_of(&out), "Failed");
        assert!(
            !out.to_lowercase()
                .contains("content-type: application/json"),
            "{out}"
        );
    }

    #[tokio::test]
    async fn a_print_with_dump_writes_the_page_and_the_timeline() {
        let png = reyin_fixtures::input("gradient_400x300.png");
        let directory = tempfile::tempdir().unwrap();
        let request = print_request(&png);
        let out = roundtrip_bytes(None, Some(target(directory.path())), &request).await;
        assert!(out.starts_with("HTTP/1.1 200"), "{out}");
        assert_eq!(
            body_of(&out),
            "Completed",
            "the reply is unchanged by --dump"
        );
        let mut names: Vec<String> = std::fs::read_dir(directory.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names.len(), 2, "{names:?}");
        assert!(
            names[0].starts_with("job-") && names[0].ends_with("-000000.png"),
            "{names:?}"
        );
        assert!(names[1].ends_with(".timeline.log"), "{names:?}");
        let timeline = std::fs::read_to_string(directory.path().join(&names[1])).unwrap();
        assert!(
            timeline.lines().any(|line| line == "Printed(0)"),
            "{timeline}"
        );
        let page = std::fs::read(directory.path().join(&names[0])).unwrap();
        let same = reyin_sim::dump::compare_png(&page, &page, 128).unwrap();
        assert!(same.equal() && same.black_a > 0, "{same:?}");
    }

    #[tokio::test]
    async fn after_the_cap_a_page_is_printed_but_not_written() {
        let png = reyin_fixtures::input("gradient_400x300.png");
        let directory = tempfile::tempdir().unwrap();
        // Room for one job: its page and its timeline.
        let capped = target_with(directory.path(), super::DumpBudget::new(2, u64::MAX));
        let request = print_request(&png);
        for _ in 0..2 {
            let out = roundtrip_bytes(None, Some(capped.clone()), &request).await;
            assert!(out.starts_with("HTTP/1.1 200"), "{out}");
            assert_eq!(body_of(&out), "Completed", "the print still succeeds");
        }
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 2);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn dumped_files_are_private_to_their_owner() {
        use std::os::unix::fs::PermissionsExt as _;
        let png = reyin_fixtures::input("gradient_400x300.png");
        let directory = tempfile::tempdir().unwrap();
        let out = roundtrip_bytes(None, Some(target(directory.path())), &print_request(&png)).await;
        assert!(out.starts_with("HTTP/1.1 200"), "{out}");
        for entry in std::fs::read_dir(directory.path()).unwrap() {
            let mode = entry.unwrap().metadata().unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    /// A request refused by the Host or Origin check writes nothing, and neither does a read.
    #[tokio::test]
    async fn refused_requests_and_reads_write_nothing() {
        let directory = tempfile::tempdir().unwrap();
        for request in [
            format!(
                "POST /print HTTP/1.1\r\n{BASE}Origin: http://evil.example\r\nContent-Length: 3\r\n\r\nabc"
            ),
            "POST /print HTTP/1.1\r\nHost: evil.example\r\nConnection: close\r\nContent-Length: 3\r\n\r\nabc"
                .to_string(),
            // Not refused: a read, which must not write either.
            format!("GET /printers HTTP/1.1\r\n{BASE}\r\n"),
        ] {
            let _ = roundtrip_with(Some("http://localhost:8080"), Some(directory.path()), &request)
                .await;
        }
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
    }

    async fn roundtrip_bytes(
        allowed: Option<&str>,
        dump: Option<std::sync::Arc<super::DumpTarget>>,
        request: &[u8],
    ) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let options = super::ServeOptions {
            allowed: allowed.map(std::sync::Arc::from),
            dump,
            ..Default::default()
        };
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let _ = hyper::server::conn::http1::Builder::new()
                .serve_connection(
                    hyper_util::rt::TokioIo::new(stream),
                    hyper::service::service_fn(move |r| super::handle(r, options.clone())),
                )
                .await;
        });
        let mut client = tokio::net::TcpStream::connect(addr).await.unwrap();
        client.write_all(request).await.unwrap();
        let mut out = Vec::new();
        let mut buf = vec![0u8; 4096];
        while let Ok(n) = client.read(&mut buf).await {
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    /// Start `serve` on a loopback port with these limits and return its address.
    async fn serve_with(limits: super::Limits) -> std::net::SocketAddr {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let options = super::ServeOptions {
            limits,
            ..Default::default()
        };
        tokio::spawn(super::serve(listener, options));
        addr
    }

    /// Everything the server sends before it closes the connection or `wait` passes.
    async fn read_reply(client: &mut tokio::net::TcpStream, wait: std::time::Duration) -> String {
        use tokio::io::AsyncReadExt;
        let mut out = Vec::new();
        let _ = tokio::time::timeout(wait, client.read_to_end(&mut out)).await;
        String::from_utf8_lossy(&out).into_owned()
    }

    fn short_limits(max_connections: usize) -> super::Limits {
        super::Limits {
            max_connections,
            header_timeout: std::time::Duration::from_millis(300),
            body_timeout: std::time::Duration::from_millis(300),
        }
    }

    #[tokio::test]
    async fn a_full_server_refuses_the_next_connection_at_once_and_recovers() {
        use tokio::io::AsyncWriteExt;
        let cap = 4;
        // Deadlines far beyond the test, so nothing times out while the cap is held.
        let secs = std::time::Duration::from_secs(60);
        let addr = serve_with(super::Limits {
            max_connections: cap,
            header_timeout: secs,
            body_timeout: secs,
        })
        .await;
        let request = format!("GET /printers HTTP/1.1\r\n{BASE}\r\n");
        let mut idle = Vec::new();
        let mut refusal = String::new();
        // Connect until the server answers 503: the idle ones are accepted first.
        for _ in 0..cap * 3 {
            let mut client = tokio::net::TcpStream::connect(addr).await.unwrap();
            let wait = std::time::Duration::from_millis(300);
            let got = read_reply(&mut client, wait).await;
            if got.starts_with("HTTP/1.1 503") {
                refusal = got;
                break;
            }
            // Accepted: it sent nothing and nothing came back, so it holds its slot.
            idle.push(client);
        }
        assert!(refusal.starts_with("HTTP/1.1 503"), "no refusal: {refusal}");
        assert!(
            idle.len() <= cap,
            "{} connections were accepted",
            idle.len()
        );
        drop(idle);
        // The slots free as the server sees the closes: poll, bounded.
        for _ in 0..50 {
            let mut again = tokio::net::TcpStream::connect(addr).await.unwrap();
            again.write_all(request.as_bytes()).await.unwrap();
            let got = read_reply(&mut again, std::time::Duration::from_millis(300)).await;
            if got.starts_with("HTTP/1.1 200") {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        panic!("the server never recovered");
    }

    #[tokio::test]
    async fn a_client_that_never_finishes_its_headers_is_cut_off() {
        use tokio::io::AsyncWriteExt;
        let addr = serve_with(short_limits(4)).await;
        let mut slow = tokio::net::TcpStream::connect(addr).await.unwrap();
        slow.write_all(b"GET /printers HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Slow: ")
            .await
            .unwrap();
        let started = std::time::Instant::now();
        // The server closes (read_to_end returns) well inside the 5 s the test would allow.
        let _ = read_reply(&mut slow, std::time::Duration::from_secs(5)).await;
        assert!(started.elapsed() < std::time::Duration::from_secs(3));
    }

    #[tokio::test]
    async fn a_body_that_stops_arriving_gets_408() {
        use tokio::io::AsyncWriteExt;
        let addr = serve_with(short_limits(4)).await;
        let mut slow = tokio::net::TcpStream::connect(addr).await.unwrap();
        slow.write_all(
            format!("POST /print HTTP/1.1\r\n{BASE}Content-Length: 1000\r\n\r\nabc").as_bytes(),
        )
        .await
        .unwrap();
        let reply = read_reply(&mut slow, std::time::Duration::from_secs(5)).await;
        assert!(reply.starts_with("HTTP/1.1 408"), "{reply}");
    }

    #[test]
    fn the_host_must_be_this_computer() {
        use super::host_allowed;
        for ok in [
            "localhost",
            "localhost:8632",
            "LocalHost:80",
            "127.0.0.1",
            "127.0.0.1:8632",
            "127.0.0.2:1",
            "[::1]",
            "[::1]:8632",
        ] {
            assert!(host_allowed(Some(ok)), "{ok}");
        }
        for bad in [
            "",
            "x",
            "evil.example",
            "evil.example:8632",
            "localhost.evil.example",
            "127.0.0.1.evil.example",
            "127.0.0.1.evil.example:8632",
            "localhost@evil.example",
            "127.0.0.1@evil.example",
            "evil.example#127.0.0.1",
            "localhost:",
            "localhost:port",
            "127.0.0.1:80:80",
            "192.168.1.5",
            "10.0.0.1:8632",
            "0.0.0.0:8632",
            "[::]:8632",
            "[::1",
            "[::1]x",
            "[::1]:",
            "[::1]:p",
            "::1",
            "[127.0.0.1]",
            "[localhost]",
            "[::ffff:127.0.0.1]:8632",
            "[::ffff:8.8.8.8]",
            "127.0.0.1 ",
            " localhost",
        ] {
            assert!(!host_allowed(Some(bad)), "{bad:?}");
        }
        assert!(!host_allowed(None), "a missing Host is refused");
    }

    #[tokio::test]
    async fn a_request_for_another_host_is_refused_on_every_route() {
        // DNS rebinding: the page is same-origin to its own name, so no Origin header is sent.
        for line in [
            "GET /printers HTTP/1.1",
            "POST /print HTTP/1.1",
            "OPTIONS /print HTTP/1.1",
            "OPTIONS /printers HTTP/1.1",
            "GET /nothing HTTP/1.1",
            "DELETE /printers HTTP/1.1",
        ] {
            for host in [
                "evil.example:8632",
                "127.0.0.1.evil.example",
                "192.168.1.5:8632",
            ] {
                let req = format!(
                    "{line}\r\nHost: {host}\r\nConnection: close\r\nContent-Length: 3\r\n\r\nabc"
                );
                for allowed in [None, Some("*"), Some("http://evil.example:8632")] {
                    let out = roundtrip(allowed, &req).await;
                    assert!(out.starts_with("HTTP/1.1 403"), "{line} {host}: {out}");
                    assert!(out.ends_with("host not allowed\n"), "{out}");
                    assert!(!out.contains("Zebra"), "{out}");
                    assert!(!out.to_lowercase().contains("access-control-"), "{out}");
                }
            }
        }
    }

    #[tokio::test]
    async fn a_request_with_no_host_is_refused_and_loopback_names_still_work() {
        let out = roundtrip(None, "GET /printers HTTP/1.0\r\nConnection: close\r\n\r\n").await;
        assert!(
            out.starts_with("HTTP/1.1 403") || out.starts_with("HTTP/1.0 403"),
            "{out}"
        );
        for host in ["localhost:8632", "127.0.0.1", "[::1]:8632"] {
            let req =
                format!("GET /printers HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
            let out = roundtrip(None, &req).await;
            assert!(out.starts_with("HTTP/1.1 200"), "{host}: {out}");
        }
    }
}
