//! Daemon end-to-end: simulator print engine, IPP queue, authenticated control.
#![allow(
    clippy::unwrap_used,
    clippy::field_reassign_with_default,
    clippy::collapsible_if
)]

use std::path::Path;
use std::time::Duration;

use reyin_ipp::codec::{Attribute, Group, Request, Value, Version, encode_request};
use reyind::config::Config;
use reyind::daemon;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpStream, UnixStream};

fn test_config(dir: &Path) -> Config {
    let mut config = Config::default();
    config.data_dir = dir.to_path_buf();
    config.ipp.bind = vec!["127.0.0.1:0".parse().unwrap()];
    config.ipp.tls.mode = "disabled".into();
    config.hub.enabled = false;
    config.control.socket = Some(dir.join("control.sock"));
    config
}

async fn rpc(
    stream: &mut BufReader<tokio::net::unix::OwnedReadHalf>,
    write: &mut tokio::net::unix::OwnedWriteHalf,
    request: serde_json::Value,
) -> serde_json::Value {
    let mut text = serde_json::to_string(&request).unwrap();
    text.push(char::from(10));
    write.write_all(text.as_bytes()).await.unwrap();
    let mut line = String::new();
    stream.read_line(&mut line).await.unwrap();
    serde_json::from_str(&line).unwrap()
}

fn get_printer_request(slug: &str) -> Vec<u8> {
    let request = Request {
        version: Version::V2_0,
        document_offset: 0,
        operation: 0x000B,
        request_id: 3,
        groups: vec![(
            Group::Operation,
            vec![
                Attribute {
                    name: "attributes-charset".into(),
                    values: vec![Value::Charset("utf-8".into())],
                },
                Attribute {
                    name: "attributes-natural-language".into(),
                    values: vec![Value::NaturalLanguage("en".into())],
                },
                Attribute {
                    name: "printer-uri".into(),
                    values: vec![Value::Uri(format!("ipp://localhost/ipp/print/{slug}"))],
                },
            ],
        )],
    };
    encode_request(&request).expect("encode request")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sim_daemon_serves_ipp_and_authenticated_control() {
    let dir = tempfile::tempdir().unwrap();
    let config = test_config(dir.path());
    let daemon = daemon::start(&config, true, false)
        .await
        .expect("daemon start");

    assert!(
        !daemon.ipp_addrs().is_empty(),
        "IPP should serve the simulator printer"
    );
    let addr = daemon.ipp_addrs()[0];

    // IPP surface: Get-Printer-Attributes succeeds (status 0x0000).
    let slug = {
        let socket = UnixStream::connect(daemon.socket()).await.unwrap();
        let (read, mut write) = socket.into_split();
        let mut reader = BufReader::new(read);
        let token = std::fs::read_to_string(daemon.token_path()).unwrap();
        let bad = rpc(
            &mut reader,
            &mut write,
            serde_json::json!({"jsonrpc":"2.0","id":1,"method":"auth","params":{"token":"wrong"}}),
        )
        .await;
        assert_eq!(bad["error"]["code"], -32001);

        let auth = rpc(
            &mut reader,
            &mut write,
            serde_json::json!({"jsonrpc":"2.0","id":2,"method":"auth","params":{"token":token}}),
        )
        .await;
        assert_eq!(auth["result"]["authenticated"], true);

        let printers = rpc(
            &mut reader,
            &mut write,
            serde_json::json!({"jsonrpc":"2.0","id":3,"method":"printers"}),
        )
        .await;
        assert_eq!(printers["result"].as_array().unwrap().len(), 1);

        let status = rpc(
            &mut reader,
            &mut write,
            serde_json::json!({"jsonrpc":"2.0","id":4,"method":"status"}),
        )
        .await;
        assert_eq!(status["result"]["mode"], "print-server");
        let slug = status["result"]["queues"][0]["slug"]
            .as_str()
            .expect("queue slug")
            .to_string();

        let jobs = rpc(
            &mut reader,
            &mut write,
            serde_json::json!({"jsonrpc":"2.0","id":5,"method":"jobs"}),
        )
        .await;
        assert!(jobs["result"].as_array().unwrap().is_empty());

        let queue_id = status["result"]["queues"][0]["id"]
            .as_str()
            .expect("queue id");
        let share = rpc(
            &mut reader,
            &mut write,
            serde_json::json!({"jsonrpc":"2.0","id":7,"method":"share","params":{"printer":queue_id,"shared":true}}),
        )
        .await;
        assert_eq!(share["result"]["shared"], true);

        let unknown = rpc(
            &mut reader,
            &mut write,
            serde_json::json!({"jsonrpc":"2.0","id":6,"method":"pair"}),
        )
        .await;
        assert_eq!(unknown["error"]["code"], -32004);
        slug
    };

    let body = get_printer_request(&slug);
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let head = format!(
        "POST /ipp/print/{slug} HTTP/1.1
Host: localhost
Content-Type: application/ipp
Content-Length: {}
Connection: close

",
        body.len()
    );
    stream.write_all(head.as_bytes()).await.unwrap();
    stream.write_all(&body).await.unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.unwrap();
    let split = response
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("headers")
        + 4;
    let ipp = &response[split..];
    assert!(ipp.len() >= 4);
    assert_eq!(u16::from_be_bytes([ipp[2], ipp[3]]), 0x0000);

    daemon.shutdown().await;
    assert!(!daemon_socket_exists(&config));
}

fn daemon_socket_exists(config: &Config) -> bool {
    config
        .control
        .socket
        .as_deref()
        .map(|path| path.exists())
        .unwrap_or(false)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn control_socket_is_owner_only() {
    let dir = tempfile::tempdir().unwrap();
    let config = test_config(dir.path());
    let daemon = daemon::start(&config, true, false).await.unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(daemon.socket())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
        let token_mode = std::fs::metadata(daemon.token_path())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(token_mode, 0o600);
    }
    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hub_mode_starts_and_stops() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = test_config(dir.path());
    config.hub.enabled = true;
    config.hub.bind = Some("127.0.0.1:0".parse().unwrap());
    config.hub.root_key = Some("11".repeat(32));
    config.ipp.enabled = false;
    let daemon = daemon::start(&config, true, false).await.unwrap();
    assert_eq!(daemon.hub_addrs().len(), 1);
    let addr = daemon.hub_addrs()[0];
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(TcpStream::connect(addr).await.is_ok());
    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hub_only_daemon_starts() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = test_config(dir.path());
    config.hub.enabled = true;
    config.hub.bind = Some("127.0.0.1:0".parse().unwrap());
    config.hub.root_key = Some("22".repeat(32));
    let daemon = daemon::start_hub_only(&config).await.unwrap();
    assert_eq!(daemon.hub_addrs().len(), 1);
    daemon.shutdown().await;
}

#[test]
fn config_file_loads_and_rejects_bad_tls_mode() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("reyind.toml");
    std::fs::write(
        &path,
        r#"data_dir = "/tmp/reyind-test"
[ipp]
enabled = true
bind = ["127.0.0.1:0"]
tls = { mode = "disabled" }
"#,
    )
    .unwrap();
    let loaded = reyind::config::load(Some(&path), &reyind::config::Overrides::default()).unwrap();
    assert_eq!(
        loaded.data_dir,
        std::path::PathBuf::from("/tmp/reyind-test")
    );
    assert_eq!(loaded.ipp.tls.mode, "disabled");

    std::fs::write(
        &path,
        r#"data_dir = "/tmp/reyind-test"
[ipp]
enabled = true
bind = ["127.0.0.1:0"]
tls = { mode = "bogus" }
"#,
    )
    .unwrap();
    assert!(reyind::config::load(Some(&path), &reyind::config::Overrides::default()).is_err());
}

#[test]
fn pdf_worker_child_starts_and_waits_for_frames() {
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_reyind"))
        .arg("--pdf-worker")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("spawn pdf worker");
    std::thread::sleep(std::time::Duration::from_millis(100));
    assert!(
        child.try_wait().unwrap().is_none(),
        "worker should wait for frames"
    );
    let _ = child.kill();
    let _ = child.wait();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn methods_before_auth_are_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let config = test_config(dir.path());
    let daemon = daemon::start(&config, true, false).await.unwrap();
    let socket = UnixStream::connect(daemon.socket()).await.unwrap();
    let (read, mut write) = socket.into_split();
    let mut reader = BufReader::new(read);
    let response = rpc(
        &mut reader,
        &mut write,
        serde_json::json!({"jsonrpc":"2.0","id":1,"method":"printers"}),
    )
    .await;
    assert_eq!(response["error"]["code"], -32001);
    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oversized_control_line_is_rejected_without_waiting_for_newline() {
    let dir = tempfile::tempdir().unwrap();
    let config = test_config(dir.path());
    let daemon = daemon::start(&config, true, false).await.unwrap();
    let socket = UnixStream::connect(daemon.socket()).await.unwrap();
    let (read, mut write) = socket.into_split();
    let mut reader = BufReader::new(read);
    let big = vec![b'a'; 70 * 1024];
    write.write_all(&big).await.unwrap();
    let mut line = String::new();
    let read_result = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        reader.read_line(&mut line),
    )
    .await
    .expect("server should answer promptly")
    .expect("read");
    assert!(read_result > 0);
    assert!(line.contains("request too large"), "got: {line}");
    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn token_is_removed_on_shutdown_and_can_be_disabled() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = test_config(dir.path());
    config.control.require_token = false;
    let daemon = daemon::start(&config, true, false).await.unwrap();
    assert!(!daemon.token_path().exists());
    let socket = UnixStream::connect(daemon.socket()).await.unwrap();
    let (read, mut write) = socket.into_split();
    let mut reader = BufReader::new(read);
    let status = rpc(
        &mut reader,
        &mut write,
        serde_json::json!({"jsonrpc":"2.0","id":1,"method":"status"}),
    )
    .await;
    assert_eq!(status["result"]["mode"], "print-server");
    let token_path = daemon.token_path().to_path_buf();
    daemon.shutdown().await;
    assert!(!token_path.exists());

    let dir = tempfile::tempdir().unwrap();
    let mut config = test_config(dir.path());
    config.control.require_token = true;
    let daemon = daemon::start(&config, true, false).await.unwrap();
    let token_path = daemon.token_path().to_path_buf();
    assert!(token_path.exists());
    daemon.shutdown().await;
    assert!(!token_path.exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn non_loopback_binds_are_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = test_config(dir.path());
    config.ipp.bind = vec!["0.0.0.0:0".parse().unwrap()];
    assert!(daemon::start(&config, true, false).await.is_err());

    let dir = tempfile::tempdir().unwrap();
    let mut config = test_config(dir.path());
    config.hub.enabled = true;
    config.hub.bind = Some("0.0.0.0:0".parse().unwrap());
    config.hub.root_key = Some("33".repeat(32));
    assert!(daemon::start_hub_only(&config).await.is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hub_workspace_id_persists_across_restarts() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = test_config(dir.path());
    config.hub.enabled = true;
    config.hub.bind = Some("127.0.0.1:0".parse().unwrap());
    config.hub.root_key = Some("44".repeat(32));
    let path = dir.path().join("hub.workspace-id");
    let first = daemon::start_hub_only(&config).await.unwrap();
    let id1 = std::fs::read_to_string(&path).unwrap();
    first.shutdown().await;
    // The lock is released when the first Daemon is dropped after shutdown;
    // under a loaded parallel test run the next start can race that drop.
    let mut attempts = 0;
    let second = loop {
        match daemon::start_hub_only(&config).await {
            Ok(second) => break second,
            Err(error) if attempts < 20 => {
                attempts += 1;
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                if attempts == 20 {
                    panic!("second hub start failed after retries: {error}");
                }
            }
            Err(error) => panic!("second hub start failed: {error}"),
        }
    };
    let id2 = std::fs::read_to_string(&path).unwrap();
    second.shutdown().await;
    assert_eq!(id1, id2);
}

#[test]
fn pdf_worker_backend_round_trips_a_frame_and_reports_invalid_pdf() {
    use reyin_pdf::PdfBackend;
    use reyin_pdf::worker::WorkerBackend;
    let backend = WorkerBackend::new(|| {
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_reyind"));
        command.arg("--pdf-worker");
        command
    });
    // The child must answer the Open frame; invalid PDF data is a protocol
    // error from the worker, which proves the IPC path, not just that the
    // process starts.
    let result = backend.open(bytes::Bytes::from_static(b"not a pdf"), None);
    assert!(result.is_err());
}

fn hayro_worker() -> reyin_pdf::worker::WorkerBackend {
    reyin_pdf::worker::WorkerBackend::new(|| {
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_reyind"));
        command.args(["--pdf-worker", "--pdf-engine", "hayro"]);
        command
    })
}

/// A minimal one-page PDF whose content stream is `content`.
fn one_page_pdf(content: &str) -> Vec<u8> {
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 288 288] /Contents 4 0 R >>".to_string(),
        format!(
            "<< /Length {} >> stream\n{content}\nendstream",
            content.len() + 1
        ),
    ];
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (i, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj {body} endobj\n", i + 1).as_bytes());
    }
    let xref = out.len();
    out.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
    );
    for offset in offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer << /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    out
}

#[test]
fn hayro_worker_renders_an_ordinary_page() {
    use reyin_model::units::Dpi;
    use reyin_pdf::PdfBackend;
    let pdf = one_page_pdf("0 g 20 20 100 100 re f");
    let mut doc = hayro_worker()
        .open(bytes::Bytes::from(pdf), None)
        .expect("ordinary page opens");
    assert_eq!(doc.page_count(), 1);
    let dpi = Dpi::square(72);
    let mut band = vec![255u8; 288 * 16];
    doc.render_band(0, dpi, 0, 16, &mut band).expect("renders");
    let mut band = vec![255u8; 288 * 16];
    doc.render_band(0, dpi, 160, 16, &mut band)
        .expect("renders");
    assert!(band.iter().any(|v| *v < 128), "the filled square must show");
}

/// A 70-byte-class "dash bomb": a dash period of one hundred-thousandth of a
/// point makes the interpreter emit billions of segments. Run in-process, hayro
/// used 8.7 GB for this input (review 2026-11-09). The worker must refuse it
/// well before that, and the parent must stay healthy. Windows has no limits
/// yet, so the test does not run there.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn hayro_worker_stops_a_dash_bomb() {
    use reyin_model::ErrorCode;
    use reyin_model::units::Dpi;
    use reyin_pdf::PdfBackend;
    let pdf = one_page_pdf("[0.00001 0.00001] 0 d 1 w 0 0 m 288 288 l S");
    let started = std::time::Instant::now();
    let result = hayro_worker()
        .open(bytes::Bytes::from(pdf), None)
        .and_then(|mut doc| {
            let mut band = vec![255u8; 2400 * 16];
            doc.render_band(0, Dpi::square(600), 0, 16, &mut band)
        });
    let error = result.expect_err("the bomb must not render");
    assert!(
        matches!(
            error.code,
            // macOS: the parent's memory watchdog. Linux: the child's own
            // allocation fails at the 1 GiB address-space limit and it dies.
            // Either way: the timeout as the last resort.
            ErrorCode::EDocumentTooLarge | ErrorCode::ETransportGone | ErrorCode::ETransportTimeout
        ),
        "unexpected error: {error}"
    );
    assert!(
        started.elapsed() < std::time::Duration::from_secs(45),
        "took {:?}",
        started.elapsed()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hub_only_shutdown_does_not_delete_another_daemons_control_files() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = test_config(dir.path());
    config.hub.enabled = true;
    config.hub.bind = Some("127.0.0.1:0".parse().unwrap());
    config.hub.root_key = Some("55".repeat(32));
    config.control.socket = Some(dir.path().join("control.sock"));
    let socket = config.control.socket.clone().unwrap();
    let token = dir.path().join("control.token");
    std::fs::write(&socket, b"marker").unwrap();
    std::fs::write(&token, b"marker").unwrap();
    let daemon = daemon::start_hub_only(&config).await.unwrap();
    daemon.shutdown().await;
    assert!(socket.exists());
    assert!(token.exists());
}

#[test]
fn config_errors_do_not_echo_secret_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("reyind.toml");
    std::fs::write(
        &path,
        r#"data_dir = "/tmp/reyind-test"
[hub]
root_key = "SECRETSECRET
"#,
    )
    .unwrap();
    let error = reyind::config::load(Some(&path), &reyind::config::Overrides::default())
        .expect_err("malformed toml");
    let text = error.to_string();
    assert!(!text.contains("SECRET"), "error leaked secret: {text}");
}

#[test]
fn service_files_are_prepared_without_an_unimplemented_notify_contract() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let unit = std::fs::read_to_string(root.join("contrib/systemd/reyind.service")).unwrap();
    assert!(!unit.contains("Type=notify"));
    assert!(!unit.contains("WatchdogSec"));
    assert!(unit.contains("NoNewPrivileges=yes"));
    let plist =
        std::fs::read_to_string(root.join("contrib/launchd/com.reyin.reyind.plist")).unwrap();
    assert!(plist.contains("com.reyin.reyind"));
    let container = std::fs::read_to_string(root.join("contrib/Containerfile")).unwrap();
    assert!(container.contains("--config"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hub_database_is_owner_only() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = test_config(dir.path());
    config.hub.enabled = true;
    config.hub.bind = Some("127.0.0.1:0".parse().unwrap());
    config.hub.root_key = Some("66".repeat(32));
    let daemon = daemon::start_hub_only(&config).await.unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let db = dir.path().join("hub.sqlite");
        let mode = std::fs::metadata(&db).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_closes_the_ipp_listener() {
    let dir = tempfile::tempdir().unwrap();
    let config = test_config(dir.path());
    let daemon = daemon::start(&config, true, false).await.unwrap();
    let addr = daemon.ipp_addrs()[0];
    daemon.shutdown().await;
    let result =
        tokio::time::timeout(std::time::Duration::from_secs(2), TcpStream::connect(addr)).await;
    assert!(result.is_err() || result.unwrap().is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn second_instance_in_one_data_dir_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let config = test_config(dir.path());
    let first = daemon::start(&config, true, false).await.unwrap();
    let second = daemon::start(&config, true, false).await;
    assert!(second.is_err());
    first.shutdown().await;
}

#[test]
fn valid_pdf_round_trips_through_the_worker_backend() {
    use reyin_pdf::PdfBackend;
    use reyin_pdf::worker::WorkerBackend;
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let pdf = std::fs::read(root.join("../../tests/fixtures/inputs/vector_2x1in.pdf")).unwrap();
    let backend = WorkerBackend::new(|| {
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_reyind"));
        command.arg("--pdf-worker");
        command
    });
    let document = backend
        .open(bytes::Bytes::from(pdf), None)
        .expect("worker opens a valid PDF");
    assert!(document.page_count() >= 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hub_sync_endpoint_answers_a_websocket_challenge() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = test_config(dir.path());
    config.hub.enabled = true;
    config.hub.bind = Some("127.0.0.1:0".parse().unwrap());
    config.hub.root_key = Some("77".repeat(32));
    config.ipp.enabled = false;
    let daemon = daemon::start(&config, true, false).await.unwrap();
    let addr = daemon.hub_addrs()[0];
    let url = format!("ws://{addr}/sync");
    let mut transport = reyin::sync::transport::ClientTransport::connect(&url, None)
        .await
        .expect("websocket upgrade");
    let frame = transport
        .recv()
        .await
        .expect("frame")
        .expect("challenge frame");
    assert!(matches!(frame, reyin::sync::codec::Frame::Challenge { .. }));
    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn data_dir_is_tightened_to_0700_even_when_preexisting() {
    let dir = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let config = test_config(dir.path());
    let daemon = daemon::start(&config, true, false).await.unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.path()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
    }
    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tokenless_mode_does_not_delete_a_preexisting_token() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = test_config(dir.path());
    config.control.require_token = false;
    let token = dir.path().join("control.token");
    std::fs::write(&token, b"external").unwrap();
    let daemon = daemon::start(&config, true, false).await.unwrap();
    daemon.shutdown().await;
    assert!(token.exists());
    assert_eq!(std::fs::read(&token).unwrap(), b"external");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_closes_an_authenticated_control_connection() {
    let dir = tempfile::tempdir().unwrap();
    let config = test_config(dir.path());
    let daemon = daemon::start(&config, true, false).await.unwrap();
    let socket = UnixStream::connect(daemon.socket()).await.unwrap();
    let (read, mut write) = socket.into_split();
    let mut reader = BufReader::new(read);
    let token = std::fs::read_to_string(daemon.token_path()).unwrap();
    let auth = rpc(
        &mut reader,
        &mut write,
        serde_json::json!({"jsonrpc":"2.0","id":1,"method":"auth","params":{"token":token}}),
    )
    .await;
    assert_eq!(auth["result"]["authenticated"], true);
    daemon.shutdown().await;
    let mut text =
        serde_json::to_string(&serde_json::json!({"jsonrpc":"2.0","id":2,"method":"status"}))
            .unwrap();
    text.push(char::from(10));
    let _ = write.write_all(text.as_bytes()).await;
    let mut line = String::new();
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        reader.read_line(&mut line),
    )
    .await;
    // EOF or a read error, never a JSON-RPC response from a still-live socket.
    assert!(
        result.is_err() || result.unwrap().unwrap_or(0) == 0,
        "expected close, got: {line}"
    );
}

#[test]
fn committed_example_config_parses() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let config = reyind::config::load(
        Some(&root.join("contrib/reyind.toml.example")),
        &reyind::config::Overrides::default(),
    )
    .expect("example config must parse");
    assert!(config.ipp.enabled);
    assert_eq!(config.ipp.tls.mode, "self-signed");
}

#[test]
fn service_files_have_the_hardening_lines() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let unit = std::fs::read_to_string(root.join("contrib/systemd/reyind.service")).unwrap();
    for key in [
        "ProtectSystem=strict",
        "ProtectHome=yes",
        "PrivateTmp=yes",
        "NoNewPrivileges=yes",
        "AmbientCapabilities=CAP_NET_BIND_SERVICE",
        "CapabilityBoundingSet=CAP_NET_BIND_SERVICE",
    ] {
        assert!(unit.contains(key), "missing {key}");
    }
    let plist = root.join("contrib/launchd/com.reyin.reyind.plist");
    assert!(
        std::fs::read_to_string(&plist)
            .unwrap()
            .contains("com.reyin.reyind")
    );
    // plutil exists only on macOS. A missing binary is Err(NotFound), but an
    // emulated container can report it as exit 127 (shell "command not found")
    // or 126 (not executable): treat both as "not available" and skip the lint.
    if let Ok(status) = std::process::Command::new("plutil")
        .arg("-lint")
        .arg(&plist)
        .status()
        && !matches!(status.code(), Some(126 | 127))
    {
        assert!(status.success(), "plist failed plutil -lint");
    }
}

#[test]
fn container_entrypoint_matches_the_example_config() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let container = std::fs::read_to_string(root.join("contrib/Containerfile")).unwrap();
    assert!(container.contains("--config"));
    assert!(!container.contains("--hub-only"));
    let config = reyind::config::load(
        Some(&root.join("contrib/reyind.toml.example")),
        &reyind::config::Overrides::default(),
    )
    .expect("example config");
    assert!(
        !config.hub.enabled,
        "template example must start as a print server"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rejected_hub_bind_leaves_no_store_or_workspace_file() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = test_config(dir.path());
    config.hub.enabled = true;
    config.hub.bind = Some("0.0.0.0:0".parse().unwrap());
    config.hub.root_key = Some("88".repeat(32));
    assert!(daemon::start_hub_only(&config).await.is_err());
    assert!(!dir.path().join("hub.sqlite").exists());
    assert!(!dir.path().join("hub.workspace-id").exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hub_admin_socket_reports_and_controls_the_hub() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = test_config(dir.path());
    config.ipp.enabled = false;
    config.hub.enabled = true;
    config.hub.bind = Some("127.0.0.1:0".parse().unwrap());
    config.hub.root_key = Some("99".repeat(32));
    config.hub.admin_socket = Some(dir.path().join("hub-admin.sock"));
    let daemon = daemon::start(&config, true, false).await.unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let path = config.hub.admin_socket.as_ref().unwrap();
        assert_eq!(
            std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(path.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
    }
    let socket = UnixStream::connect(config.hub.admin_socket.as_ref().unwrap())
        .await
        .unwrap();
    let (read, mut write) = socket.into_split();
    let mut reader = BufReader::new(read);
    let token = std::fs::read_to_string(dir.path().join("hub-admin.token")).unwrap();
    let _ = admin(
        &mut reader,
        &mut write,
        serde_json::json!({"command":"auth","token":token.trim()}),
    )
    .await;
    let status = admin(
        &mut reader,
        &mut write,
        serde_json::json!({"command":"status"}),
    )
    .await;
    assert_eq!(status["root_key"], "99".repeat(32));
    assert_eq!(status["item_quota"], 10_000);
    let quota = admin(
        &mut reader,
        &mut write,
        serde_json::json!({"command":"quota","items":123}),
    )
    .await;
    assert_eq!(quota["item_quota"], 123);
    let audit = admin(
        &mut reader,
        &mut write,
        serde_json::json!({"command":"audit","limit":10}),
    )
    .await;
    assert_eq!(audit["entries"][0]["action"], "quota_set");
    assert!(audit["count"].as_u64().unwrap() >= 1);
    assert!(dir.path().join("hub-audit.log").exists());
    let bad = admin(
        &mut reader,
        &mut write,
        serde_json::json!({"command":"quota","items":0}),
    )
    .await;
    assert!(bad["error"].is_string());
    let close = admin(
        &mut reader,
        &mut write,
        serde_json::json!({"command":"close_workspace"}),
    )
    .await;
    assert_eq!(close["closed"], "workspace");
    let reopen = admin(
        &mut reader,
        &mut write,
        serde_json::json!({"command":"reopen_workspace"}),
    )
    .await;
    assert_eq!(reopen["reopened"], "workspace");
    daemon.shutdown().await;
    assert!(!config.hub.admin_socket.as_ref().unwrap().exists());
}

async fn admin(
    reader: &mut BufReader<tokio::net::unix::OwnedReadHalf>,
    write: &mut tokio::net::unix::OwnedWriteHalf,
    request: serde_json::Value,
) -> serde_json::Value {
    let mut text = serde_json::to_string(&request).unwrap();
    text.push(char::from(10));
    write.write_all(text.as_bytes()).await.unwrap();
    let mut line = String::new();
    reader.read_line(&mut line).await.unwrap();
    serde_json::from_str(&line).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hub_admin_socket_rejects_oversized_lines() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = test_config(dir.path());
    config.ipp.enabled = false;
    config.hub.enabled = true;
    config.hub.bind = Some("127.0.0.1:0".parse().unwrap());
    config.hub.root_key = Some("99".repeat(32));
    config.hub.admin_socket = Some(dir.path().join("hub-admin.sock"));
    let daemon = daemon::start(&config, true, false).await.unwrap();
    let socket = UnixStream::connect(config.hub.admin_socket.as_ref().unwrap())
        .await
        .unwrap();
    let (read, mut write) = socket.into_split();
    let mut reader = BufReader::new(read);
    let oversized = vec![b'x'; 80 * 1024];
    let _ = write.write_all(&oversized).await;
    let _ = write.write_all(b"\n").await;
    let mut line = String::new();
    reader.read_line(&mut line).await.unwrap();
    assert!(line.contains("request too large"));
    // the server stays usable after rejecting the oversized request
    let socket = UnixStream::connect(config.hub.admin_socket.as_ref().unwrap())
        .await
        .unwrap();
    let (read, mut write) = socket.into_split();
    let mut reader = BufReader::new(read);
    let token = std::fs::read_to_string(dir.path().join("hub-admin.token")).unwrap();
    let _ = admin(
        &mut reader,
        &mut write,
        serde_json::json!({"command":"auth","token":token.trim()}),
    )
    .await;
    let status = admin(
        &mut reader,
        &mut write,
        serde_json::json!({"command":"status"}),
    )
    .await;
    assert!(status["root_key"].is_string());
    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hub_admin_bind_failure_cleans_up_startup() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = test_config(dir.path());
    config.ipp.enabled = false;
    config.hub.enabled = true;
    let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let hub_addr = probe.local_addr().unwrap();
    drop(probe);
    config.hub.bind = Some(hub_addr);
    config.hub.root_key = Some("99".repeat(32));
    // a regular file cannot be a socket parent, forcing start_admin to fail
    let blocker = dir.path().join("blocker");
    std::fs::write(&blocker, b"x").unwrap();
    config.hub.admin_socket = Some(blocker.join("admin.sock"));
    let result = daemon::start(&config, true, false).await;
    assert!(result.is_err());
    assert!(!config.control.socket.as_ref().unwrap().exists());
    assert!(!dir.path().join("control.token").exists());
    assert!(tokio::net::TcpStream::connect(hub_addr).await.is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hub_admin_socket_rejects_a_shared_parent() {
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path().join("shared");
    std::fs::create_dir(&parent).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o777)).unwrap();
    }
    let mut config = test_config(dir.path());
    config.ipp.enabled = false;
    config.hub.enabled = true;
    config.hub.bind = Some("127.0.0.1:0".parse().unwrap());
    config.hub.root_key = Some("99".repeat(32));
    config.hub.admin_socket = Some(parent.join("admin.sock"));
    let result = daemon::start(&config, true, false).await;
    assert!(result.is_err());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&parent).unwrap().permissions().mode() & 0o777,
            0o777
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hub_admin_socket_creates_a_missing_private_parent() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = test_config(dir.path());
    config.ipp.enabled = false;
    config.hub.enabled = true;
    config.hub.bind = Some("127.0.0.1:0".parse().unwrap());
    config.hub.root_key = Some("99".repeat(32));
    let parent = dir.path().join("hub-admin");
    config.hub.admin_socket = Some(parent.join("admin.sock"));
    let daemon = daemon::start(&config, true, false).await.unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&parent).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }
    let socket = UnixStream::connect(parent.join("admin.sock"))
        .await
        .unwrap();
    let (read, mut write) = socket.into_split();
    let mut reader = BufReader::new(read);
    let token = std::fs::read_to_string(dir.path().join("hub-admin.token")).unwrap();
    let _ = admin(
        &mut reader,
        &mut write,
        serde_json::json!({"command":"auth","token":token.trim()}),
    )
    .await;
    let status = admin(
        &mut reader,
        &mut write,
        serde_json::json!({"command":"status"}),
    )
    .await;
    assert!(status["root_key"].is_string());
    daemon.shutdown().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hub_admin_socket_rejects_a_symlinked_parent() {
    let dir = tempfile::tempdir().unwrap();
    let outside_root = tempfile::tempdir().unwrap();
    let outside = outside_root.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&outside, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(&outside, &link).unwrap();
    let mut config = test_config(dir.path());
    config.ipp.enabled = false;
    config.hub.enabled = true;
    config.hub.bind = Some("127.0.0.1:0".parse().unwrap());
    config.hub.root_key = Some("99".repeat(32));
    config.hub.admin_socket = Some(link.join("admin.sock"));
    let result = daemon::start(&config, true, false).await;
    assert!(result.is_err());
    assert!(!outside.join("admin.sock").exists());
}

#[test]
fn check_config_defaults_to_hayro_without_a_pdfium_warning() {
    // Hermetic: an explicit temp config and a cleared environment, so a user's
    // platform config or REYIN_* variables cannot change the result.
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("reyind.toml");
    std::fs::write(
        &config_path,
        // The file store: a test never touches the login keychain.
        format!(
            "data_dir = {:?}\n[control]\ntoken_store = \"file\"\n",
            dir.path().join("data")
        ),
    )
    .unwrap();
    let exe = env!("CARGO_BIN_EXE_reyind");
    let output = std::process::Command::new(exe)
        .env_clear()
        .arg("--config")
        .arg(&config_path)
        .arg("--check-config")
        .output()
        .expect("run reyind");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "stderr: {stderr}");
    assert!(stdout.contains("Hayro"), "engine: {stdout}");
    assert!(
        !stderr.contains("PDFium fallback enabled"),
        "a hayro build must not warn: {stderr}"
    );
}

#[cfg(not(feature = "pdfium"))]
#[test]
fn a_shipped_build_refuses_the_pdfium_engine() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("reyind.toml");
    std::fs::write(
        &config_path,
        // The file store: a test never touches the login keychain.
        format!(
            "data_dir = {:?}\n[control]\ntoken_store = \"file\"\n",
            dir.path().join("data")
        ),
    )
    .unwrap();
    for check in [true, false] {
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_reyind"));
        command
            .env_clear()
            .env("REYIN_PDF_ENGINE", "pdfium")
            .arg("--config")
            .arg(&config_path);
        if check {
            command.arg("--check-config");
        }
        let output = command.output().expect("run reyind");
        assert!(!output.status.success(), "pdfium must be refused");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("does not contain PDFium"),
            "stderr: {stderr}"
        );
    }
    // The worker child refuses it as well, so a stray flag cannot load it.
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_reyind"))
        .args(["--pdf-worker", "--pdf-engine", "pdfium"])
        .stdin(std::process::Stdio::null())
        .output()
        .expect("run worker");
    assert!(!output.status.success());
}

#[cfg(feature = "pdfium")]
#[test]
fn check_config_reports_pdfium_without_starting_a_daemon() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("reyind.toml");
    std::fs::write(
        &config_path,
        // The file store: a test never touches the login keychain.
        format!(
            "data_dir = {:?}\n[control]\ntoken_store = \"file\"\n",
            dir.path().join("data")
        ),
    )
    .unwrap();
    let exe = env!("CARGO_BIN_EXE_reyind");
    let output = std::process::Command::new(exe)
        .env_clear()
        .env("REYIN_PDF_ENGINE", "pdfium")
        .arg("--config")
        .arg(&config_path)
        .arg("--check-config")
        .output()
        .expect("run reyind");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "stderr: {stderr}");
    assert!(stdout.contains("Pdfium"), "engine: {stdout}");
    // The security summary belongs to a real start, not to a config check.
    assert!(
        !stderr.contains("PDFium fallback enabled"),
        "--check-config must not print the start warning: {stderr}"
    );
}

/// DMN-5 and DMN-6: with `[batch] enabled` the daemon starts the batch service after the
/// engine, `status` reports `batches`, the `batch.*` methods answer, and shutdown pauses
/// batches before the engine stops. With it off, `batches` is null and `batch.*` is an
/// unknown method.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn batch_daemon_lifecycle_and_status() {
    for enabled in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let mut config = test_config(dir.path());
        config.automation.enabled = true;
        config.batch.enabled = enabled;
        let daemon = daemon::start(&config, true, false).await.expect("start");
        let socket = UnixStream::connect(daemon.socket()).await.unwrap();
        let (read, mut write) = socket.into_split();
        let mut reader = BufReader::new(read);
        let token = std::fs::read_to_string(daemon.token_path()).unwrap();
        let auth = rpc(
            &mut reader,
            &mut write,
            serde_json::json!({"jsonrpc":"2.0","id":1,"method":"auth","params":{"token":token.trim()}}),
        )
        .await;
        assert!(auth["result"].is_object(), "{auth}");
        let status = rpc(
            &mut reader,
            &mut write,
            serde_json::json!({"jsonrpc":"2.0","id":2,"method":"status"}),
        )
        .await;
        if enabled {
            assert_eq!(
                status["result"]["batches"],
                serde_json::json!({"active": 0, "paused": 0})
            );
        } else {
            assert!(status["result"].get("batches").is_none());
        }
        let read_call = rpc(
            &mut reader,
            &mut write,
            serde_json::json!({"jsonrpc":"2.0","id":3,"method":"batch.read",
                "params":{"source":{"inline":"a,b\n1,2\n"},"options":{"format":"csv"}}}),
        )
        .await;
        if enabled {
            assert!(read_call["result"]["table_id"].is_string(), "{read_call}");
        } else {
            assert_eq!(read_call["error"]["code"], -32601);
        }
        let info = rpc(
            &mut reader,
            &mut write,
            serde_json::json!({"jsonrpc":"2.0","id":4,"method":"api.info"}),
        )
        .await;
        assert_eq!(
            info["result"]["features"]
                .as_array()
                .unwrap()
                .iter()
                .any(|f| f == "batch"),
            enabled
        );
        daemon.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn postgres_url_is_refused_and_never_echoed() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = test_config(dir.path());
    config.hub.enabled = true;
    config.hub.bind = Some("127.0.0.1:0".parse().unwrap());
    config.hub.root_key = Some("66".repeat(32));
    config.hub.database = Some(std::path::PathBuf::from("postgres://u:secret@h/db"));
    let error = daemon::start_hub_only(&config)
        .await
        .err()
        .expect("a postgres URL must be refused");
    assert!(matches!(error, daemon::DaemonError::Config(_)), "{error}");
    let text = error.to_string();
    assert!(text.contains("no PostgreSQL hub store"), "{text}");
    assert!(!text.contains("secret"), "error leaked the URL: {text}");
    assert!(!Path::new("postgres:").exists());
    assert!(!dir.path().join("postgres:").exists());
    // Refused before the workspace id is generated and written.
    assert!(!config.data_dir.join("hub.workspace-id").exists());
    assert!(!dir.path().join("hub.workspace-id").exists());
}

// ---- Removed hub options fail closed ----

/// Write a configuration file with `hub` as its `[hub]` section and load it through
/// `load_with_env` with no environment.
fn load_hub_section(
    dir: &Path,
    hub: &str,
    overrides: &reyind::config::Overrides,
) -> Result<Config, reyind::config::ConfigError> {
    let path = dir.join("reyind.toml");
    std::fs::write(
        &path,
        format!(
            "data_dir = {:?}\n[hub]\n{hub}",
            dir.join("data").to_str().unwrap()
        ),
    )
    .unwrap();
    reyind::config::load_with_env(Some(&path), overrides, &|_| None)
}

fn assert_auth_jwks_refused(result: Result<Config, reyind::config::ConfigError>, case: &str) {
    let error = result
        .err()
        .unwrap_or_else(|| panic!("{case}: must be refused"));
    let text = error.to_string();
    assert!(
        text.contains(reyind::config::REMOVED_AUTH_JWKS_MESSAGE),
        "{case}: {text}"
    );
}

#[test]
fn a_configuration_with_auth_jwks_refuses_to_start() {
    let dir = tempfile::tempdir().unwrap();
    let none = reyind::config::Overrides::default();
    for (case, hub) in [
        (
            "a value, hub enabled",
            "enabled = true\nauth_jwks = \"x\"\n",
        ),
        ("a value, hub off", "enabled = false\nauth_jwks = \"x\"\n"),
        (
            "a URL, hub off",
            "enabled = false\nauth_jwks = \"https://issuer.example/jwks\"\n",
        ),
        ("empty, hub off", "enabled = false\nauth_jwks = \"\"\n"),
    ] {
        assert_auth_jwks_refused(load_hub_section(dir.path(), hub, &none), case);
    }
    // The value is never echoed.
    let error = load_hub_section(
        dir.path(),
        "enabled = false\nauth_jwks = \"/secret/keys.json\"\n",
        &none,
    )
    .err()
    .unwrap();
    assert!(!error.to_string().contains("/secret/"), "{error}");
    // Without the key the same configuration loads.
    load_hub_section(dir.path(), "enabled = false\n", &none).unwrap();
}

#[test]
fn the_hub_auth_jwks_override_refuses_to_start() {
    let dir = tempfile::tempdir().unwrap();
    for value in ["x", ""] {
        let overrides = reyind::config::Overrides {
            hub_auth_jwks: Some(value.into()),
            ..Default::default()
        };
        assert_auth_jwks_refused(
            load_hub_section(dir.path(), "enabled = false\n", &overrides),
            &format!("override {value:?}"),
        );
    }
}

#[test]
fn a_postgres_hub_database_is_refused_at_load_without_echoing_it() {
    let dir = tempfile::tempdir().unwrap();
    let none = reyind::config::Overrides::default();
    for url in [
        "postgres://u:secret@h/db",
        "postgresql://u:secret@h/db",
        "POSTGRES://u:secret@h/db",
        " postgres://u:secret@h/db",
        "mysql://u:secret@h/db",
    ] {
        let error = load_hub_section(
            dir.path(),
            &format!("enabled = false\ndatabase = {url:?}\n"),
            &none,
        )
        .err()
        .unwrap_or_else(|| panic!("{url}: must be refused"));
        let text = error.to_string();
        assert!(text.contains("no PostgreSQL hub store"), "{text}");
        assert!(!text.contains("secret"), "error leaked the URL: {text}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_configuration_built_in_code_with_auth_jwks_does_not_start() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = test_config(dir.path());
    config.hub.auth_jwks = Some(String::new());
    let error = daemon::start(&config, true, false)
        .await
        .err()
        .expect("auth_jwks must be refused with the hub off");
    assert!(matches!(error, daemon::DaemonError::Config(_)), "{error}");
    assert!(
        error
            .to_string()
            .contains(reyind::config::REMOVED_AUTH_JWKS_MESSAGE),
        "{error}"
    );
    // Refused before the control socket is created.
    assert!(!dir.path().join("control.sock").exists());
    config.hub.enabled = true;
    config.hub.bind = Some("127.0.0.1:0".parse().unwrap());
    config.hub.root_key = Some("66".repeat(32));
    let error = daemon::start_hub_only(&config)
        .await
        .err()
        .expect("auth_jwks must be refused by a hub-only start");
    assert!(
        error
            .to_string()
            .contains(reyind::config::REMOVED_AUTH_JWKS_MESSAGE),
        "{error}"
    );
    assert!(!dir.path().join("hub.workspace-id").exists());
}

#[test]
fn a_run_with_hub_auth_jwks_refuses_to_start() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("reyind.toml");
    std::fs::write(
        &config,
        format!(
            "data_dir = {:?}\n[ipp]\nbind = [\"127.0.0.1:0\"]\n[control]\nsocket = {:?}\ntoken_store = \"file\"\n[hub]\nenabled = false\n",
            dir.path().join("data").to_str().unwrap(),
            dir.path().join("control.sock").to_str().unwrap()
        ),
    )
    .unwrap();
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_reyind"))
        .arg("--config")
        .arg(&config)
        .args(["--hub-auth-jwks", "/etc/reyin/jwks.json"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn reyind");
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if std::time::Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("reyind started with --hub-auth-jwks");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let mut stderr = String::new();
    std::io::Read::read_to_string(&mut child.stderr.take().unwrap(), &mut stderr).unwrap();
    assert!(!status.success(), "{stderr}");
    assert!(
        stderr.contains(reyind::config::REMOVED_AUTH_JWKS_MESSAGE),
        "{stderr}"
    );
    assert!(!stderr.contains("/etc/reyin/jwks.json"), "{stderr}");
    assert!(!dir.path().join("data").exists());
}

#[test]
fn help_does_not_show_the_removed_hub_auth_jwks_flag() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_reyind"))
        .arg("--help")
        .output()
        .expect("run reyind --help");
    assert!(output.status.success());
    let help = String::from_utf8_lossy(&output.stdout);
    assert!(help.contains("--hub-admin-socket"), "{help}");
    assert!(!help.contains("hub-auth-jwks"), "{help}");
}

/// Send one IPP request (with `document` after it) and return the raw IPP reply.
async fn ipp_exchange(
    addr: std::net::SocketAddr,
    slug: &str,
    request: &Request,
    document: &[u8],
) -> Vec<u8> {
    let mut body = encode_request(request).unwrap();
    body.extend_from_slice(document);
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let head = format!(
        "POST /ipp/print/{slug} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/ipp\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).await.unwrap();
    stream.write_all(&body).await.unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.unwrap();
    let split = response.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
    response.split_off(split)
}

fn ipp_status(reply: &[u8]) -> u16 {
    u16::from_be_bytes([reply[2], reply[3]])
}

fn print_pdf_request(slug: &str) -> Request {
    let mut request = reyin_ipp::codec::parse_request(&get_printer_request(slug)).unwrap();
    request.operation = 0x0002;
    request.groups[0].1.extend([
        Attribute {
            name: "requesting-user-name".into(),
            values: vec![Value::NameWithoutLanguage("tester".into())],
        },
        Attribute {
            name: "document-format".into(),
            values: vec![Value::MimeMediaType("application/pdf".into())],
        },
    ]);
    request
}

/// PDF input is off by default: with the default configuration the daemon does
/// not advertise PDF and refuses a PDF Print-Job; `[pdf] input = true` advertises
/// it and renders the job in the hayro worker.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pdf_input_is_off_by_default_and_renders_when_turned_on() {
    for input in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let mut config = test_config(dir.path());
        config.pdf.input = input;
        // The daemon renders PDF in `reyind --pdf-worker`; this test binary is not it.
        let worker = Some(env!("CARGO_BIN_EXE_reyind").into());
        let daemon = daemon::start_with_worker(&config, true, false, worker)
            .await
            .expect("daemon start");
        let addr = daemon.ipp_addrs()[0];
        let socket = UnixStream::connect(daemon.socket()).await.unwrap();
        let (read, mut write) = socket.into_split();
        let mut reader = BufReader::new(read);
        let token = std::fs::read_to_string(daemon.token_path()).unwrap();
        let call = |id: u32, method: &str, params: serde_json::Value| serde_json::json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
        rpc(
            &mut reader,
            &mut write,
            call(1, "auth", serde_json::json!({"token": token})),
        )
        .await;
        let status = rpc(
            &mut reader,
            &mut write,
            call(2, "status", serde_json::json!({})),
        )
        .await;
        let queue = &status["result"]["queues"][0];
        let slug = queue["slug"].as_str().unwrap().to_string();
        let id = queue["id"].as_str().unwrap();
        rpc(
            &mut reader,
            &mut write,
            call(
                3,
                "share",
                serde_json::json!({"printer": id, "shared": true}),
            ),
        )
        .await;

        let request = reyin_ipp::codec::parse_request(&get_printer_request(&slug)).unwrap();
        let attributes = ipp_exchange(addr, &slug, &request, &[]).await;
        let advertised = attributes.windows(15).any(|w| w == b"application/pdf");
        assert_eq!(
            advertised, input,
            "document-format-supported with input = {input}"
        );

        let pdf = one_page_pdf("0 g 20 20 100 100 re f");
        let reply = ipp_exchange(addr, &slug, &print_pdf_request(&slug), &pdf).await;
        if !input {
            assert_eq!(
                ipp_status(&reply),
                0x040A,
                "client-error-document-format-not-supported"
            );
        } else {
            assert_eq!(ipp_status(&reply), 0x0000);
            let mut state = String::new();
            for _ in 0..300 {
                let jobs = rpc(
                    &mut reader,
                    &mut write,
                    call(4, "jobs", serde_json::json!({})),
                )
                .await;
                state = jobs["result"][0]["state"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                if matches!(state.as_str(), "Completed" | "Failed" | "Canceled") {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            assert_eq!(state, "Completed");
        }
        daemon.shutdown().await;
    }
}
