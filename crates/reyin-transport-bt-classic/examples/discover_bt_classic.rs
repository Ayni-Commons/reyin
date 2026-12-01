//! List paired Bluetooth Classic printers visible to the current user.

use std::time::Duration;

use reyin_model::transport::TransportProvider;
use reyin_transport_bt_classic::BtClassicProvider;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let provider = BtClassicProvider::new();
    for device in provider.discover(Duration::from_secs(10)).await? {
        let name = device
            .ids
            .bt_name
            .unwrap_or_else(|| "<unnamed>".to_string());
        println!("{}  {}", device.address.address, name);
    }
    Ok(())
}
