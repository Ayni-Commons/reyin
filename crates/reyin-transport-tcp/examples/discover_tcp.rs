//! List raw TCP printers advertising `_pdl-datastream._tcp` or `_printer._tcp` on the LAN.
//!
//! Requires the `discovery` feature: `cargo run --example discover_tcp --features discovery`.

use std::time::Duration;

use reyin_model::transport::TransportProvider;
use reyin_transport_tcp::TcpProvider;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let provider = TcpProvider::new();
    for device in provider.discover(Duration::from_secs(5)).await? {
        let model = device.ids.bt_name.as_deref().unwrap_or("unknown model");
        println!("{}  ({model})", device.address.address);
    }
    Ok(())
}
