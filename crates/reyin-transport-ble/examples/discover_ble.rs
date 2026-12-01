//! List BLE printers visible to the current user.

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
async fn run() -> Result<(), Box<dyn std::error::Error>> {
    use std::time::Duration;

    use reyin_model::transport::TransportProvider;
    use reyin_transport_ble::BleProvider;

    let provider = BleProvider::new();
    for device in provider.discover(Duration::from_secs(5)).await? {
        println!("{}", device.address.address);
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(run())?;
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    println!(
        "BleProvider::new() is only available on Linux, macOS and Windows; \
         on this target build one with BleProvider::with_backend (e.g. HostBackend)."
    );
    Ok(())
}
