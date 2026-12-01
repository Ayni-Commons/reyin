//! Write a payload to a raw TCP printer and print any reply.
//!
//! Usage: `cargo run --example send -- <host:port> [payload]`
//! The default payload is the ZPL status request `~HS`. Set `REYIN_READ_SECS` to
//! change how long the example waits for a reply (default 2 s; 0 skips reading).

use std::time::Duration;

use reyin_model::transport::{DeviceAddress, TransportKind, TransportProvider};
use reyin_transport_tcp::TcpProvider;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let destination = args.next().unwrap_or_else(|| "127.0.0.1:9100".into());
    let payload = args.next().unwrap_or_else(|| "~HS".into());

    let provider = TcpProvider::new();
    let address = DeviceAddress {
        kind: TransportKind::Tcp,
        address: destination.clone(),
    };
    let link = provider.open(&address, &Default::default()).await?;
    link.write_all(payload.as_bytes()).await?;
    println!("wrote {} bytes to {destination}", payload.len());

    let read_secs: u64 = std::env::var("REYIN_READ_SECS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(2);
    if read_secs > 0 {
        let mut reply = [0u8; 4096];
        let count = link
            .read(&mut reply, Duration::from_secs(read_secs))
            .await?;
        println!("{count} reply bytes: {:?}", &reply[..count]);
    }
    link.close().await?;
    Ok(())
}
