//! Batch example: plan a batch of three rows over a built-in template, start it and wait for
//! it on the simulator. No default real provider is built.
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use reyin::batch::{BatchSpec, BatchState, Settings, StartMode, TemplateRef};
use reyin::data::{
    ColumnBinding, ColumnMapping, ColumnRef, Format, Limits, SourceInfo, TableBuilder,
    ValidateOptions, map,
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let template = reyin::templates::builtin::get("builtin:asset-tag").ok_or("no such template")?;

    // The rows: a table with a header, mapped column by column onto the template variables.
    let mut table = TableBuilder::new(SourceInfo::new(Format::Json), Limits::default());
    table.headers(["asset_id", "owner"])?;
    for (i, owner) in ["Ada", "Grace", "Edsger"].into_iter().enumerate() {
        table.push_text_row(i as u64 + 2, [format!("NB-2026-{i:03}"), owner.to_owned()])?;
    }
    let mapping = ColumnMapping::new(
        template
            .variables
            .iter()
            .map(|v| ColumnBinding::new(v.key.clone(), ColumnRef::ByHeader(v.key.clone())))
            .collect(),
    );
    let mut validate = ValidateOptions::default();
    validate.untrusted = true;
    let records = map(&table.finish(), &mapping, &template.variables, &validate)?;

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

    let service = manager.batch_service(Settings::default())?;
    let mut spec = BatchSpec::new(
        TemplateRef::Document(Box::new(template)),
        records,
        printer.id,
    );
    spec.title = "batch example".to_owned();
    spec.header_confirmed = true;
    let plan = service.plan(spec)?;
    assert!(plan.preview().startable, "the plan has blocking findings");
    let started = service.start_plan(plan, "batch-example", StartMode::Immediate)?;

    let end = Instant::now() + Duration::from_secs(20);
    while !service.status(&started.id)?.state.is_finished() {
        assert!(Instant::now() < end, "the batch did not finish");
        std::thread::sleep(Duration::from_millis(50));
    }
    let status = service.status(&started.id)?;
    assert_eq!(status.state, BatchState::Completed);
    println!(
        "batch-print: {} rows printed on the simulator",
        status.record.counts.printed
    );
    assert_eq!(device.printed().len(), 3);
    service.shutdown()?;
    manager.shutdown()?;
    drop(manager);
    let _ = std::fs::remove_dir_all(data_dir);
    Ok(())
}
