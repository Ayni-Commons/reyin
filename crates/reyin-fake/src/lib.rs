//! The fake print path: submit a rendered label to a simulated printer.
//!
//! This is the shared test path (the "fake contract"): the editor and the
//! server exercise the same API the real backends use, but against a
//! simulated Zebra device, so a job completes with no hardware.
#![forbid(unsafe_code)]

use std::sync::Arc;
use std::time::Duration;

/// The simulated printers offered by the fake path.
pub const FAKE_PRINTERS: [&str; 3] = ["Zebra ZD421", "Zebra GK420d", "Zebra ZT411"];

/// The names of the simulated printers offered by the fake path.
pub fn list_fake_printers() -> Vec<String> {
    FAKE_PRINTERS.iter().map(|s| s.to_string()).collect()
}

/// Print a rendered label (PNG bytes) to the named simulated printer and return
/// the resulting job state.
pub fn print_to_fake_device(png: &[u8], name: &str) -> Result<reyin::JobState, reyin::Error> {
    let data_dir = std::env::temp_dir().join(format!("reyin-fake-{}", reyin::JobId::new()));
    let device = reyin::sim::SimDevice::new(reyin::sim::Emulator::Zpl, "zebra-zd421-203", name);
    let provider = reyin::sim::SimProvider::new();
    provider.add(device.clone());

    let mut builder = reyin::Manager::builder()
        .data_dir(&data_dir)
        .transport(Arc::new(provider));
    for driver in reyin::Drivers::all() {
        builder = builder.driver(driver);
    }

    let manager = reyin::blocking::Manager::from_builder(builder)?;
    let discovered = manager.discover(Duration::from_millis(10))?;
    let printer_info = discovered.first().expect("simulated printer discovered");
    let printer = manager.printer(&printer_info.id)?;

    let info = printer.print(
        reyin::Document::Bytes {
            format: reyin::DocumentFormat::Png,
            data: png.to_vec().into(),
        },
        reyin::PrintOptions {
            media_size: Some(reyin::MediaSize {
                width: reyin::Um::from_mm(50),
                length: Some(reyin::Um::from_mm(37)),
            }),
            ..Default::default()
        },
    )?;
    let state = info.state;

    manager.shutdown()?;
    drop(printer);
    drop(manager);
    let _ = std::fs::remove_dir_all(data_dir);
    Ok(state)
}

/// Print a rendered label (PNG bytes) to the default fake printer.
pub fn print_to_fake(png: &[u8]) -> Result<reyin::JobState, reyin::Error> {
    print_to_fake_device(png, FAKE_PRINTERS[0])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_png_prints_end_to_end_on_the_fake() {
        let png = reyin_fixtures::input("gradient_400x300.png");
        let state = print_to_fake(&png).expect("print completes");
        assert_eq!(state, reyin::JobState::Completed);
    }

    #[test]
    fn lists_three_fake_printers() {
        assert_eq!(
            list_fake_printers(),
            vec!["Zebra ZD421", "Zebra GK420d", "Zebra ZT411"]
        );
    }
}
