//! Template facade example: pick a built-in template, check it, merge two records into it
//! and print the labels on the simulator. No default real provider is built.
use std::{sync::Arc, time::Duration};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let template = reyin::templates::builtin::get("builtin:asset-tag").ok_or("no such template")?;
    let issues = reyin::templates::Engine::new().check(&template);
    assert!(
        issues.is_empty(),
        "the built-in template has issues: {issues:?}"
    );
    // The catalog ships a sample record per template; a second one shows a merge of two rows.
    let sample = reyin::templates::builtin::sample("builtin:asset-tag").ok_or("no sample")?;
    let mut second = sample.clone();
    second.insert("owner".into(), "Ada Lovelace".into());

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
        reyin::Document::Label {
            doc: Box::new(template),
            data: vec![sample, second],
        },
        reyin::PrintOptions::default(),
    )?;
    assert_eq!(info.state, reyin::JobState::Completed);
    println!(
        "template-print: {} labels printed on the simulator",
        device.printed().len()
    );
    assert_eq!(device.printed().len(), 2);
    manager.shutdown()?;
    drop(printer);
    drop(manager);
    let _ = std::fs::remove_dir_all(data_dir);
    Ok(())
}
