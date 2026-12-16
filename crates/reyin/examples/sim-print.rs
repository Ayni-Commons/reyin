//! Runnable simulator example. No default real provider is built.
use std::{sync::Arc, time::Duration};
fn main() -> Result<(), reyin::Error> {
    let data_dir = std::env::temp_dir().join(format!("reyin-example-{}", reyin::JobId::new()));
    let device =
        reyin::sim::SimDevice::new(reyin::sim::Emulator::Zpl, "zebra-zd421-203", "example");
    let provider = reyin::sim::SimProvider::new();
    provider.add(device.clone());
    let mut builder = reyin::Manager::builder()
        .data_dir(&data_dir)
        .transport(Arc::new(provider));
    for driver in reyin::Drivers::all() {
        builder = builder.driver(driver);
    }
    let manager = reyin::blocking::Manager::from_builder(builder)?;
    let printer = manager.discover(Duration::from_millis(10))?.remove(0);
    let printer = manager.printer(&printer.id)?;
    let info = printer.print(
        reyin::Document::Bytes {
            format: reyin::DocumentFormat::Raw(reyin::Language::Zpl),
            data: b"^XA^PW8^LL1^FO0,0^GFA,1,1,1,F0^FS^XZ".as_slice().into(),
        },
        reyin::PrintOptions {
            media_size: Some(reyin::MediaSize {
                width: reyin::Um::from_mm(20),
                length: Some(reyin::Um::from_mm(10)),
            }),
            ..Default::default()
        },
    )?;
    assert_eq!(info.state, reyin::JobState::Completed);
    assert_eq!(device.printed().len(), 1);
    println!("sim-print: 1 label printed on the simulator");
    manager.shutdown()?;
    drop(printer);
    drop(manager);
    let _ = std::fs::remove_dir_all(data_dir);
    Ok(())
}
