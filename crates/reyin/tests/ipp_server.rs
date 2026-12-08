//! End-to-end IPP server test over the simulator (feature ipp-server).
#![cfg(feature = "ipp-server")]
#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::time::Duration;

use reyin::ipp::IppConfig;
use reyin_ipp::codec::{Attribute, Group, Request, Value, Version, encode_request};
use reyin_sim::{Emulator, SimDevice, SimProvider};

/// A ZPL driver that vouches for itself: core refuses batch jobs (untrusted values)
/// on a driver that is not `automation_safe`.
struct VouchedZpl(reyin_driver_zpl::ZplDriver);

impl reyin_model::driver::Driver for VouchedZpl {
    fn raw_filter(
        &self,
        profile: &reyin_model::device::DeviceProfile,
    ) -> Option<reyin_model::driver::RawFilter> {
        self.0.raw_filter(profile)
    }
    fn id(&self) -> &'static str {
        self.0.id()
    }
    fn language(&self) -> reyin_model::document::Language {
        self.0.language()
    }
    fn capabilities(
        &self,
        profile: &reyin_model::device::DeviceProfile,
    ) -> reyin_model::capabilities::Capabilities {
        self.0.capabilities(profile)
    }
    fn automation_safe(&self) -> bool {
        true
    }
    fn native_copies(&self, profile: &reyin_model::device::DeviceProfile) -> bool {
        self.0.native_copies(profile)
    }
    fn printable_width(
        &self,
        profile: &reyin_model::device::DeviceProfile,
        options: &reyin_model::options::ResolvedOptions,
    ) -> Result<reyin_model::units::Dots, reyin_model::Error> {
        self.0.printable_width(profile, options)
    }
    fn new_job(
        &self,
        profile: &reyin_model::device::DeviceProfile,
        setup: &reyin_model::raster::JobSetup,
    ) -> Result<Box<dyn reyin_model::driver::JobEncoder>, reyin_model::Error> {
        self.0.new_job(profile, setup)
    }
    fn settings_commands(
        &self,
        profile: &reyin_model::device::DeviceProfile,
        options: &reyin_model::options::ResolvedOptions,
        out: &mut Vec<u8>,
    ) -> Result<(), reyin_model::Error> {
        self.0.settings_commands(profile, options, out)
    }
    fn status_query(&self) -> Option<reyin_model::driver::StatusQuery> {
        self.0.status_query()
    }
    fn parse_status(
        &self,
        reply: &[u8],
    ) -> Result<reyin_model::driver::StatusParse, reyin_model::Error> {
        self.0.parse_status(reply)
    }
    fn probe(&self) -> Option<reyin_model::driver::ProbeQuery> {
        self.0.probe()
    }
    fn parse_probe(&self, reply: &[u8]) -> Option<reyin_model::driver::Identity> {
        self.0.parse_probe(reply)
    }
    fn confirmation(&self) -> reyin_model::driver::Confirmation {
        self.0.confirmation()
    }
    fn cancel_commands(&self, out: &mut Vec<u8>) -> Option<()> {
        self.0.cancel_commands(out)
    }
    fn feed_commands(&self, out: &mut Vec<u8>) -> Option<()> {
        self.0.feed_commands(out)
    }
    fn calibrate_commands(&self, out: &mut Vec<u8>) -> Option<()> {
        self.0.calibrate_commands(out)
    }
    fn identify_commands(&self, out: &mut Vec<u8>) -> Option<()> {
        self.0.identify_commands(out)
    }
}

fn get_printer_request(slug: &str) -> Vec<u8> {
    let request = Request {
        version: Version::V2_0,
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
                    values: vec![Value::Uri(format!("ipp://127.0.0.1/ipp/print/{slug}"))],
                },
            ],
        )],
        document_offset: 0,
    };
    encode_request(&request).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn serves_a_simulated_printer_over_ipp() {
    let dir = tempfile::tempdir().unwrap();
    let device = SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "ipp-server");
    let provider = SimProvider::new();
    provider.add(device);
    let manager = reyin::Manager::builder()
        .data_dir(dir.path())
        .driver(Arc::new(reyin_driver_zpl::ZplDriver))
        .transport(Arc::new(provider))
        .build()
        .await
        .unwrap();
    manager.discover(Duration::from_millis(50)).await.unwrap();
    let config = IppConfig {
        bind: vec!["127.0.0.1:0".parse().unwrap()],
        ..IppConfig::default()
    };
    let server = reyin::ipp::serve(manager, config).await.unwrap();
    let queues = server.queues();
    assert!(!queues.is_empty());
    let slug = queues[0].slug.clone();
    let addr = server.addrs()[0];
    let body = get_printer_request(&slug);
    let head = format!(
        "POST /ipp/print/{slug} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/ipp\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    tokio::io::AsyncWriteExt::write_all(&mut stream, head.as_bytes())
        .await
        .unwrap();
    tokio::io::AsyncWriteExt::write_all(&mut stream, &body)
        .await
        .unwrap();
    let mut response = Vec::new();
    tokio::io::AsyncReadExt::read_to_end(&mut stream, &mut response)
        .await
        .unwrap();
    let split = response.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
    let ipp = &response[split..];
    assert_eq!(u16::from_be_bytes([ipp[2], ipp[3]]), 0x0000);
    server.stop().await.unwrap();
}

/// Spec test `ipp::batch_origin_listed_as_api`, as implemented: the IPP queue
/// lists only the jobs it accepted, so a batch chunk never shows up as a local
/// job. A core job that came from a batch chunk is not an IPP job: Get-Jobs does
/// not list it, and the listing still succeeds. (The IPP queue lists jobs it
/// accepted itself; it never reads the origin of other core jobs, so the
/// `JobOrigin::Batch` variant cannot reach the IPP surface.)
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn batch_origin_job_is_not_listed_and_listing_succeeds() {
    let dir = tempfile::tempdir().unwrap();
    let device = SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "ipp-batch");
    let provider = SimProvider::new();
    provider.add(device);
    let manager = reyin::Manager::builder()
        .data_dir(dir.path())
        .driver(Arc::new(VouchedZpl(reyin_driver_zpl::ZplDriver)))
        .transport(Arc::new(provider))
        .build()
        .await
        .unwrap();
    let printers = manager.discover(Duration::from_millis(50)).await.unwrap();
    let printer = manager.printer(&printers[0].id).await.unwrap();
    // Batch jobs carry untrusted values (core refuses them otherwise) and cannot be
    // raw, so the chunk is a raster image on a driver that vouches for itself.
    printer
        .submit_with(reyin::SubmitRequest {
            document: reyin::Document::Bytes {
                format: reyin::DocumentFormat::Png,
                data: reyin_fixtures::input("gradient_400x300.png").into(),
            },
            options: reyin::PrintOptions {
                media_size: Some(reyin::MediaSize {
                    width: reyin::Um::from_mm(50),
                    length: Some(reyin::Um::from_mm(25)),
                }),
                ..Default::default()
            },
            title: "batch chunk".into(),
            origin: reyin::JobOrigin::Batch {
                batch: "01HZX5Q7M9T3V8N2K4B6D0F1GA".into(),
                chunk: 1,
            },
            hold: true,
            reprint_safe: false,
            contains_secrets: false,
            render_time: None,
            untrusted_values: true,
            value_source: Default::default(),
        })
        .await
        .unwrap();
    let config = IppConfig {
        bind: vec!["127.0.0.1:0".parse().unwrap()],
        ..IppConfig::default()
    };
    let server = reyin::ipp::serve(manager, config).await.unwrap();
    let slug = server.queues()[0].slug.clone();
    let addr = server.addrs()[0];
    let request = Request {
        version: Version::V2_0,
        operation: 0x000A,
        request_id: 9,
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
                    values: vec![Value::Uri(format!("ipp://127.0.0.1/ipp/print/{slug}"))],
                },
                Attribute {
                    name: "which-jobs".into(),
                    values: vec![Value::Keyword("all".into())],
                },
            ],
        )],
        document_offset: 0,
    };
    let body = encode_request(&request).unwrap();
    let head = format!(
        "POST /ipp/print/{slug} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/ipp\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    tokio::io::AsyncWriteExt::write_all(&mut stream, head.as_bytes())
        .await
        .unwrap();
    tokio::io::AsyncWriteExt::write_all(&mut stream, &body)
        .await
        .unwrap();
    let mut response = Vec::new();
    tokio::io::AsyncReadExt::read_to_end(&mut stream, &mut response)
        .await
        .unwrap();
    let split = response.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
    let ipp = &response[split..];
    assert_eq!(
        u16::from_be_bytes([ipp[2], ipp[3]]),
        0x0000,
        "successful-ok"
    );
    assert!(
        !ipp.windows(6).any(|w| w == b"job-id"),
        "the batch chunk is not an IPP job and is not listed"
    );
    server.stop().await.unwrap();
}

/// POST one IPP request (plus an optional document) and return the IPP bytes.
async fn post_ipp(
    addr: std::net::SocketAddr,
    slug: &str,
    request: &Request,
    doc: &[u8],
) -> Vec<u8> {
    let mut body = encode_request(request).unwrap();
    body.extend_from_slice(doc);
    let head = format!(
        "POST /ipp/print/{slug} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/ipp\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    tokio::io::AsyncWriteExt::write_all(&mut stream, head.as_bytes())
        .await
        .unwrap();
    tokio::io::AsyncWriteExt::write_all(&mut stream, &body)
        .await
        .unwrap();
    let mut response = Vec::new();
    tokio::io::AsyncReadExt::read_to_end(&mut stream, &mut response)
        .await
        .unwrap();
    let split = response.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
    response[split..].to_vec()
}

fn operation_request(slug: &str, operation: u16, extra: Vec<Attribute>) -> Request {
    let mut attributes = vec![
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
            values: vec![Value::Uri(format!("ipp://127.0.0.1/ipp/print/{slug}"))],
        },
    ];
    attributes.extend(extra);
    Request {
        version: Version::V2_0,
        operation,
        request_id: 21,
        groups: vec![(Group::Operation, attributes)],
        document_offset: 0,
    }
}

/// The bytes that follow `name` (tag and name already matched) in an IPP
/// response: skip the name and the 2-byte value length.
fn value_after<'a>(ipp: &'a [u8], name: &str) -> &'a [u8] {
    let at = ipp
        .windows(name.len())
        .position(|w| w == name.as_bytes())
        .unwrap_or_else(|| panic!("{name} missing from the response"));
    &ipp[at + name.len() + 2..]
}

/// Print-Job with a document format and no `media` attribute; returns the
/// job id and the response.
async fn print_without_media(
    addr: std::net::SocketAddr,
    slug: &str,
    format: &str,
    doc: &[u8],
) -> (i32, Vec<u8>) {
    let request = operation_request(
        slug,
        0x0002,
        vec![Attribute {
            name: "document-format".into(),
            values: vec![Value::MimeMediaType(format.into())],
        }],
    );
    let ipp = post_ipp(addr, slug, &request, doc).await;
    assert_eq!(u16::from_be_bytes([ipp[2], ipp[3]]), 0x0000, "Print-Job");
    let id = i32::from_be_bytes(value_after(&ipp, "job-id")[..4].try_into().unwrap());
    (id, ipp)
}

/// Get-Job-Attributes until the job leaves pending/processing.
async fn settled(addr: std::net::SocketAddr, slug: &str, job_id: i32) -> (i32, String) {
    for _ in 0..100 {
        let request = operation_request(
            slug,
            0x0009,
            vec![Attribute {
                name: "job-id".into(),
                values: vec![Value::Integer(job_id)],
            }],
        );
        let ipp = post_ipp(addr, slug, &request, &[]).await;
        let state = i32::from_be_bytes(value_after(&ipp, "job-state")[..4].try_into().unwrap());
        if !matches!(state, 3 | 5) {
            // The value length is the two bytes just before the value.
            let reasons = value_after(&ipp, "job-state-reasons");
            let at = ipp.len() - reasons.len();
            let len = u16::from_be_bytes([ipp[at - 2], ipp[at - 1]]) as usize;
            let reason = String::from_utf8(reasons[..len].to_vec()).unwrap();
            return (state, reason);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("job {job_id} never settled");
}

async fn sim_ipp_server(dir: &std::path::Path) -> reyin::ipp::IppServer {
    let provider = SimProvider::new();
    provider.add(SimDevice::new(
        Emulator::Zpl,
        "zebra-zd421-203",
        "ipp-media",
    ));
    let manager = reyin::Manager::builder()
        .data_dir(dir)
        .driver(Arc::new(reyin_driver_zpl::ZplDriver))
        .transport(Arc::new(provider))
        .build()
        .await
        .unwrap();
    manager.discover(Duration::from_millis(50)).await.unwrap();
    let config = IppConfig {
        bind: vec!["127.0.0.1:0".parse().unwrap()],
        ..IppConfig::default()
    };
    reyin::ipp::serve(manager, config).await.unwrap()
}

/// A Print-Job that names no `media` prints on the simulated printer (the
/// advertised default is applied) instead of ending aborted.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_job_without_media_completes_on_the_simulator() {
    let dir = tempfile::tempdir().unwrap();
    let server = sim_ipp_server(dir.path()).await;
    let slug = server.queues()[0].slug.clone();
    let addr = server.addrs()[0];
    let png = reyin_fixtures::input("gradient_400x300.png");
    let (job_id, _) = print_without_media(addr, &slug, "image/png", &png).await;
    let (state, reason) = settled(addr, &slug, job_id).await;
    assert_eq!((state, reason.as_str()), (9, "none"), "completed");
    server.stop().await.unwrap();
}

/// A job the core cannot print ends aborted and says why (never `none`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_job_that_cannot_print_ends_aborted_with_a_reason() {
    let dir = tempfile::tempdir().unwrap();
    let server = sim_ipp_server(dir.path()).await;
    let slug = server.queues()[0].slug.clone();
    let addr = server.addrs()[0];
    let (job_id, _) = print_without_media(addr, &slug, "image/png", b"not a png at all").await;
    let (state, reason) = settled(addr, &slug, job_id).await;
    assert_eq!(state, 8, "aborted");
    assert_ne!(reason, "none");
    assert!(
        [
            "document-format-error",
            "document-unprintable-error",
            "aborted-by-system"
        ]
        .contains(&reason.as_str()),
        "unexpected reason {reason}"
    );
    server.stop().await.unwrap();
}
