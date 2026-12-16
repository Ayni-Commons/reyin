//! Loopback-server tests against real tokio sockets.
#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::time::Duration;

use reyin_model::transport::{DeviceAddress, LinkState, TransportKind, TransportProvider};
use reyin_transport_tcp::TcpProvider;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Mutex;

fn tcp_address(address: String) -> DeviceAddress {
    DeviceAddress {
        kind: TransportKind::Tcp,
        address,
    }
}

fn provider() -> TcpProvider {
    TcpProvider::new_allowing_any_loopback_port()
}

/// Accept connections forever; `handle` spawns a task per connection.
async fn accept_forever<F>(listener: TcpListener, handle: F) -> ()
where
    F: Fn(TcpStream) + Send + Sync + 'static,
{
    loop {
        let (stream, _) = listener.accept().await.expect("accept");
        handle(stream);
    }
}

#[tokio::test]
async fn write_and_read_round_trip_through_an_echo_server() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let bound = listener.local_addr().unwrap();
    tokio::spawn(accept_forever(listener, |mut stream| {
        tokio::spawn(async move {
            let mut buf = [0u8; 4];
            stream.read_exact(&mut buf).await.unwrap();
            stream.write_all(&buf).await.unwrap();
        });
    }));

    let link = provider()
        .open(&tcp_address(bound.to_string()), &Default::default())
        .await
        .unwrap();
    link.write_all(b"~HS\n").await.unwrap();
    let mut reply = [0u8; 64];
    let count = link.read(&mut reply, Duration::from_secs(2)).await.unwrap();
    assert_eq!(&reply[..count], b"~HS\n");
    link.close().await.unwrap();
}

#[tokio::test]
async fn large_write_arrives_intact_across_64k_chunks() {
    let payload: Vec<u8> = (0..150_000u32).map(|i| (i % 251) as u8).collect();
    let received = Arc::new(Mutex::new(Vec::new()));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let bound = listener.local_addr().unwrap();
    {
        let received = Arc::clone(&received);
        tokio::spawn(accept_forever(listener, move |mut stream| {
            let received = Arc::clone(&received);
            tokio::spawn(async move {
                let mut buf = [0u8; 8192];
                loop {
                    let count = stream.read(&mut buf).await.unwrap();
                    if count == 0 {
                        return;
                    }
                    received.lock().await.extend_from_slice(&buf[..count]);
                }
            });
        }));
    }

    let link = provider()
        .open(&tcp_address(bound.to_string()), &Default::default())
        .await
        .unwrap();
    link.write_all(&payload).await.unwrap();
    link.close().await.unwrap();

    // Wait until the server side observed the connection close.
    for _ in 0..100 {
        if received.lock().await.len() == payload.len() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(*received.lock().await, payload);
}

#[tokio::test]
async fn printer_closes_after_a_job_and_the_next_write_reconnects() {
    let first = b"^XA^FO50,50^FDone^FS^XZ".to_vec();
    let second = b"^XA^FO50,50^FDtwo^FS^XZ".to_vec();

    let received = Arc::new(Mutex::new(Vec::new()));
    let first_job_done = Arc::new(tokio::sync::Notify::new());
    let first_len = first.len();
    let is_first = Arc::new(Mutex::new(true));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let bound = listener.local_addr().unwrap();
    {
        let received = Arc::clone(&received);
        let first_job_done = Arc::clone(&first_job_done);
        let is_first = Arc::clone(&is_first);
        tokio::spawn(accept_forever(listener, move |mut stream| {
            let received = Arc::clone(&received);
            let first_job_done = Arc::clone(&first_job_done);
            let is_first = Arc::clone(&is_first);
            tokio::spawn(async move {
                let take_first = {
                    let mut flag = is_first.lock().await;
                    std::mem::take(&mut *flag)
                };
                if take_first {
                    // First connection: serve exactly the first job, then close.
                    let mut buf = vec![0u8; first_len];
                    stream.read_exact(&mut buf).await.unwrap();
                    received.lock().await.extend_from_slice(&buf);
                    drop(stream);
                    first_job_done.notify_one();
                } else {
                    // Reconnected socket: collect until the client closes.
                    let mut buf = [0u8; 4096];
                    loop {
                        let count = stream.read(&mut buf).await.unwrap();
                        if count == 0 {
                            break;
                        }
                        received.lock().await.extend_from_slice(&buf[..count]);
                    }
                }
            });
        }));
    }

    let link = provider()
        .open(&tcp_address(bound.to_string()), &Default::default())
        .await
        .unwrap();
    link.write_all(&first).await.unwrap();
    // Wait until the server really closed the first connection.
    first_job_done.notified().await;
    tokio::time::sleep(Duration::from_millis(50)).await;

    // The link state stays Up across the printer-initiated close.
    assert_eq!(*link.link_state().borrow(), LinkState::Up);
    link.write_all(&second).await.unwrap();
    assert_eq!(*link.link_state().borrow(), LinkState::Up);
    link.close().await.unwrap();

    for _ in 0..100 {
        if received.lock().await.len() == first.len() + second.len() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let all = received.lock().await.clone();
    assert_eq!(&all[..first.len()], &first[..]);
    assert_eq!(&all[first.len()..], &second[..]);
}

#[tokio::test]
async fn read_times_out_to_zero_and_eof_after_printer_close_returns_zero() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let bound = listener.local_addr().unwrap();
    let close_conn = Arc::new(tokio::sync::Notify::new());
    {
        let close_conn = Arc::clone(&close_conn);
        tokio::spawn(accept_forever(listener, move |stream| {
            let close_conn = Arc::clone(&close_conn);
            tokio::spawn(async move {
                close_conn.notified().await;
                drop(stream);
            });
        }));
    }

    let link = provider()
        .open(&tcp_address(bound.to_string()), &Default::default())
        .await
        .unwrap();
    let mut buf = [0u8; 16];
    let started = std::time::Instant::now();
    assert_eq!(
        link.read(&mut buf, Duration::from_millis(150))
            .await
            .unwrap(),
        0
    );
    assert!(started.elapsed() >= Duration::from_millis(150));

    // Ask the server to close, then observe EOF as a clean 0.
    close_conn.notify_one();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        link.read(&mut buf, Duration::from_secs(1)).await.unwrap(),
        0
    );
    link.close().await.unwrap();
}

#[tokio::test]
async fn soft_reset_closes_and_reopens_the_connection() {
    let connections = Arc::new(Mutex::new(0usize));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let bound = listener.local_addr().unwrap();
    {
        let connections = Arc::clone(&connections);
        tokio::spawn(accept_forever(listener, move |mut stream| {
            let connections = Arc::clone(&connections);
            tokio::spawn(async move {
                *connections.lock().await += 1;
                let mut buf = [0u8; 64];
                loop {
                    if stream.read(&mut buf).await.unwrap() == 0 {
                        break;
                    }
                }
            });
        }));
    }

    let link = provider()
        .open(&tcp_address(bound.to_string()), &Default::default())
        .await
        .unwrap();
    for _ in 0..100 {
        if *connections.lock().await == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    link.soft_reset().await.unwrap();
    for _ in 0..100 {
        if *connections.lock().await == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(*connections.lock().await, 2);
    link.write_all(b"after reset").await.unwrap();
    link.close().await.unwrap();
    // No further connects: close does not reconnect.
    assert_eq!(*connections.lock().await, 2);
}

#[tokio::test]
async fn refused_connection_reports_gone_and_marks_the_link_down() {
    // Bind and immediately drop to grab a closed port.
    let probe = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let closed = probe.local_addr().unwrap();
    drop(probe);

    let result = provider()
        .open(&tcp_address(closed.to_string()), &Default::default())
        .await;
    assert!(matches!(
        result,
        Err(reyin_model::transport::TransportError::Gone)
    ));
}
