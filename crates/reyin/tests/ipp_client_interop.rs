//! Automated IPP client interoperability subset against the IPP server.
//!
//! This is the software half of the IPP client matrix: raw IPP operations sent over
//! TCP, exactly as a client would send them. Physical clients and printers are
//! owner-required and tracked separately in docs/interop.md.

#![cfg(all(feature = "ipp-server", feature = "sim", feature = "drivers-zpl"))]
#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::time::Duration;

use reyin_ipp::codec::{Attribute, Group, Request, Value, Version, encode_request};
use reyin_sim::{Emulator, SimDevice, SimProvider};

fn attr(name: &str, values: Vec<Value>) -> Attribute {
    Attribute {
        name: name.to_string(),
        values,
    }
}

fn base_attrs(slug: &str) -> Vec<Attribute> {
    vec![
        attr("attributes-charset", vec![Value::Charset("utf-8".into())]),
        attr(
            "attributes-natural-language",
            vec![Value::NaturalLanguage("en".into())],
        ),
        attr(
            "printer-uri",
            vec![Value::Uri(format!("ipp://localhost/ipp/print/{slug}"))],
        ),
    ]
}

fn operation_with_document(op: u16, slug: &str, extra: Vec<Attribute>, document: &[u8]) -> Vec<u8> {
    let mut body = operation(op, slug, extra);
    body.extend_from_slice(document);
    body
}

fn operation(op: u16, slug: &str, extra: Vec<Attribute>) -> Vec<u8> {
    let mut attrs = base_attrs(slug);
    attrs.extend(extra);
    let request = Request {
        version: Version::V2_0,
        operation: op,
        request_id: 7,
        groups: vec![(Group::Operation, attrs)],
        document_offset: 0,
    };
    encode_request(&request).expect("encode request")
}

async fn post(addr: std::net::SocketAddr, slug: &str, body: &[u8]) -> Vec<u8> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let head = format!(
        "POST /ipp/print/{slug} HTTP/1.1
Host: localhost
Content-Type: application/ipp
Content-Length: {}
Connection: close

",
        body.len()
    );
    let mut stream = tokio::net::TcpStream::connect(addr).await.expect("connect");
    stream.write_all(head.as_bytes()).await.unwrap();
    stream.write_all(body).await.unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.unwrap();
    let split = response
        .windows(4)
        .position(|w| w == [13, 10, 13, 10])
        .expect("headers")
        + 4;
    response[split..].to_vec()
}

fn status(response: &[u8]) -> u16 {
    assert!(response.len() >= 4);
    u16::from_be_bytes([response[2], response[3]])
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn automated_ipp_client_matrix_operations() {
    let dir = tempfile::tempdir().unwrap();
    let device = SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "interop");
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
    let server = reyin::ipp::serve(
        manager,
        reyin::ipp::IppConfig {
            bind: vec!["127.0.0.1:0".parse().unwrap()],
            tls: reyin::ipp::TlsMode::Disabled,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let addr = server.addrs()[0];
    let slug = server.queues()[0].slug.clone();

    // Get-Printer-Attributes (IPP/2.0 client behaviour).
    let body = operation(0x000B, &slug, vec![]);
    assert_eq!(status(&post(addr, &slug, &body).await), 0x0000);

    // Validate-Job with the client's document format.
    let body = operation(
        0x0004,
        &slug,
        vec![
            attr(
                "requesting-user-name",
                vec![Value::NameWithoutLanguage("interop".into())],
            ),
            attr(
                "job-name",
                vec![Value::NameWithoutLanguage("validate".into())],
            ),
            attr(
                "document-format",
                vec![Value::MimeMediaType("image/png".into())],
            ),
        ],
    );
    assert_eq!(status(&post(addr, &slug, &body).await), 0x0000);

    // Print-Job with a real PNG document (client submits a job).
    let png = reyin_fixtures::input("grey16_400x300.png");
    let body = operation_with_document(
        0x0002,
        &slug,
        vec![
            attr(
                "requesting-user-name",
                vec![Value::NameWithoutLanguage("interop".into())],
            ),
            attr(
                "job-name",
                vec![Value::NameWithoutLanguage("interop-job".into())],
            ),
            attr(
                "document-format",
                vec![Value::MimeMediaType("image/png".into())],
            ),
        ],
        &png,
    );
    assert_eq!(status(&post(addr, &slug, &body).await), 0x0000);

    // Get-Jobs.
    let body = operation(
        0x000A,
        &slug,
        vec![attr(
            "requesting-user-name",
            vec![Value::NameWithoutLanguage("interop".into())],
        )],
    );
    assert_eq!(status(&post(addr, &slug, &body).await), 0x0000);

    // Cancel-Job without a job-id is a client error, not a crash.
    let body = operation(0x0008, &slug, vec![]);
    let cancel = status(&post(addr, &slug, &body).await);
    assert_eq!(
        cancel, 0x0400,
        "cancel without job-id should be bad-request"
    );

    // Unknown operation is refused with server-error-operation-not-supported.
    let body = operation(0x7FFF, &slug, vec![]);
    let unknown = status(&post(addr, &slug, &body).await);
    assert_eq!(unknown, 0x0501, "unknown operation status");

    server.stop().await.unwrap();
}
