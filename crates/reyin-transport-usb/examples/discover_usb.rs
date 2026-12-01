//! List USB printers visible to the current user.

use std::time::Duration;

use reyin_model::transport::TransportProvider;
use reyin_transport_usb::UsbProvider;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let provider = UsbProvider::new();
    for device in provider.discover(Duration::from_secs(5)).await? {
        println!("{}", device.address.address);
    }
    Ok(())
}
