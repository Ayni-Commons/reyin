//! The public WebSocket accept helpers, used from outside the crate as another
//! endpoint (for example a workspace-creation endpoint) would use them.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use futures_util::SinkExt;
use reyin_sync::SyncError;
use reyin_sync::codec::Frame;
use reyin_sync::transport::{
    FIRST_FRAME_TIMEOUT, MAX_MESSAGE_BYTES, SYNC_PROTOCOL, accept_sync_socket,
    check_plaintext_listener, error_frame,
};
use tokio::net::TcpListener;
use tokio_tungstenite::client_async;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};

fn request(
    path: &str,
    protocol: Option<&str>,
) -> tokio_tungstenite::tungstenite::handshake::client::Request {
    let mut request = format!("ws://hub.test{path}")
        .into_client_request()
        .unwrap();
    if let Some(protocol) = protocol {
        request
            .headers_mut()
            .insert("Sec-WebSocket-Protocol", protocol.parse().unwrap());
    }
    request
}

/// Run the client handshake against `accept_sync_socket` over an in-memory pipe
/// and return the HTTP status the client saw on refusal, or None on success.
async fn handshake_status(path: &str, protocol: Option<&str>) -> Option<u16> {
    let (client, server) = tokio::io::duplex(64 * 1024);
    let accept = tokio::spawn(async move { accept_sync_socket(server).await.map(|_| ()) });
    let result = client_async(request(path, protocol), client).await;
    let accepted = accept.await.unwrap();
    match result {
        Ok(_) => {
            assert!(accepted.is_ok());
            None
        }
        Err(WsError::Http(response)) => {
            assert!(accepted.is_err());
            Some(response.status().as_u16())
        }
        Err(other) => panic!("unexpected client error: {other}"),
    }
}

#[tokio::test]
async fn a_wrong_path_gets_404() {
    assert_eq!(
        handshake_status("/other", Some(SYNC_PROTOCOL)).await,
        Some(404)
    );
}

#[tokio::test]
async fn a_missing_subprotocol_gets_400() {
    assert_eq!(handshake_status("/sync", None).await, Some(400));
    assert_eq!(handshake_status("/sync", Some("other.v1")).await, Some(400));
}

#[tokio::test]
async fn an_origin_header_gets_403() {
    let (client, server) = tokio::io::duplex(64 * 1024);
    let accept = tokio::spawn(async move { accept_sync_socket(server).await.map(|_| ()) });
    let mut browser = request("/sync", Some(SYNC_PROTOCOL));
    browser
        .headers_mut()
        .insert("Origin", "https://page.example".parse().unwrap());
    match client_async(browser, client).await {
        Err(WsError::Http(response)) => assert_eq!(response.status().as_u16(), 403),
        Ok(_) => panic!("a request with an Origin was accepted"),
        Err(other) => panic!("unexpected client error: {other}"),
    }
    assert!(accept.await.unwrap().is_err());
}

#[tokio::test]
async fn the_sync_path_and_subprotocol_are_accepted() {
    assert_eq!(handshake_status("/sync", Some(SYNC_PROTOCOL)).await, None);
}

#[tokio::test]
async fn an_oversized_message_is_refused() {
    let (client, server) = tokio::io::duplex(4 * MAX_MESSAGE_BYTES);
    let accept = tokio::spawn(async move { accept_sync_socket(server).await });
    let (mut socket, _) = client_async(request("/sync", Some(SYNC_PROTOCOL)), client)
        .await
        .unwrap();
    let mut transport = accept.await.unwrap().unwrap();
    let sender = tokio::spawn(async move {
        let _ = socket
            .send(Message::Binary(vec![0u8; MAX_MESSAGE_BYTES + 1]))
            .await;
        socket
    });
    let received = transport.recv().await;
    assert!(received.is_err(), "an oversized message was accepted");
    drop(sender.await.unwrap());
}

#[tokio::test]
async fn a_non_loopback_plaintext_listener_is_refused() {
    let wildcard = TcpListener::bind("0.0.0.0:0").await.unwrap();
    let error = check_plaintext_listener(&wildcard).unwrap_err();
    assert!(error.to_string().contains("E_INSECURE_CHANNEL"), "{error}");
    let loopback = TcpListener::bind("127.0.0.1:0").await.unwrap();
    check_plaintext_listener(&loopback).unwrap();
}

#[test]
fn error_frame_carries_the_wire_codes() {
    let cases = [
        (SyncError::Auth("a".to_string()), "E_AUTH"),
        (SyncError::InvalidData("b".to_string()), "E_INVALID"),
        (SyncError::Store("c".to_string()), "E_STORE"),
        (SyncError::Connection("d".to_string()), "E_CONNECTION"),
        (SyncError::Unsupported("e".to_string()), "E_UNSUPPORTED"),
        (SyncError::Crypto("f".to_string()), "E_CRYPTO"),
        (
            SyncError::InsecureChannel("g".to_string()),
            "E_INSECURE_CHANNEL",
        ),
    ];
    for (error, expected) in cases {
        match error_frame(&error) {
            Frame::Error { code, message } => {
                assert_eq!(code, expected);
                assert_eq!(message, error.to_string());
            }
            other => panic!("not an error frame: {other:?}"),
        }
    }
}

#[test]
fn the_first_frame_timeout_is_30_seconds() {
    assert_eq!(FIRST_FRAME_TIMEOUT.as_secs(), 30);
}
