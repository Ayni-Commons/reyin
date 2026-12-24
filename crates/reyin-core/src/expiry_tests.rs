//! A paused job that expires while the engine stays open, on the simulator, with the
//! wall clock moved forward instead of waiting a day.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use reyin_driver_zpl::ZplDriver;
use reyin_sim::{Emulator, Fault, SimDevice, SimProvider};

use crate::{
    Document, DocumentFormat, Job, JobOrigin, JobState, Manager, MediaSize, PauseReason,
    PrintOptions, Printer, SubmitRequest, Um,
};

const BATCH: &str = "01J00000000000000000000001";
const OTHER_BATCH: &str = "01J00000000000000000000002";

async fn build(dir: &std::path::Path, provider: SimProvider) -> Manager {
    Manager::builder()
        .data_dir(dir)
        .driver(Arc::new(ZplDriver))
        .transport(Arc::new(provider))
        // Long idle polling keeps the test deterministic.
        .poll_intervals(Duration::from_secs(3600), Duration::from_secs(3600))
        .build()
        .await
        .unwrap()
}

async fn submit(printer: &Printer, origin: JobOrigin) -> Job {
    let untrusted_values = matches!(origin, JobOrigin::Batch { .. });
    printer
        .submit_with(SubmitRequest {
            document: Document::Bytes {
                format: DocumentFormat::Png,
                data: reyin_fixtures::input("gradient_400x300.png").into(),
            },
            options: PrintOptions {
                media_size: Some(MediaSize {
                    width: Um::from_mm(100),
                    length: Some(Um::from_mm(150)),
                }),
                ..Default::default()
            },
            title: "part".into(),
            origin,
            hold: false,
            reprint_safe: false,
            contains_secrets: false,
            render_time: None,
            untrusted_values,
            value_source: Default::default(),
        })
        .await
        .unwrap()
}

fn part(batch: &str, chunk: u32) -> JobOrigin {
    JobOrigin::Batch {
        batch: batch.into(),
        chunk,
    }
}

async fn wait_for(job: &Job, state: JobState) {
    for _ in 0..1000 {
        if job.info().await.unwrap().state == state {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("job never reached {state:?}");
}

/// A part of a list print stops on paper out and waits past its 24 hours while the engine stays
/// open. The next part of the same print, already waiting at that printer, must not print by
/// itself after the gap: it is held, and only a person's release prints it. A part of another
/// print and a single label behind it still print, so one abandoned print never blocks the
/// printer. The same print's part waiting at another printer is not held. A restart afterwards
/// prints nothing by itself either.
#[tokio::test(start_paused = true)]
async fn the_next_part_of_an_expired_print_is_held() {
    let provider = SimProvider::new();
    let device = SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "SN-EXP")
        .with_faults(vec![Fault::PaperOutAfterLabels(1)]);
    // A second printer whose cover is open until the test closes it. Its queue waits for the
    // cover without starting a job, so its part of the print is still pending when the first
    // part expires, however far the paused clock jumps. No timer may end that wait: the clock
    // jumps to the next timer whenever the runtime is idle, so a slow link or a timed fault
    // would end at one of those jumps.
    let covered = SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "SN-COVER");
    covered.open_cover();
    provider.add(device.clone());
    provider.add(covered.clone());
    let dir = tempfile::tempdir().unwrap();
    let manager = build(dir.path(), provider.clone()).await;
    let found = manager.discover(Duration::from_millis(50)).await.unwrap();
    let pick = |sim: &SimDevice| {
        let info = found.iter().find(|p| p.address.address == sim.address());
        info.expect("printer by address").id.clone()
    };
    let printer = manager.printer(&pick(&device)).await.unwrap();
    let second = manager.printer(&pick(&covered)).await.unwrap();

    let stopped = submit(&printer, part(BATCH, 1)).await;
    wait_for(&stopped, JobState::Paused).await;
    let next = submit(&printer, part(BATCH, 2)).await;
    let other = submit(&printer, part(OTHER_BATCH, 1)).await;
    let single = submit(&printer, JobOrigin::Api).await;
    let elsewhere = submit(&second, part(BATCH, 3)).await;
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(next.info().await.unwrap().state, JobState::Pending);
    assert_eq!(elsewhere.info().await.unwrap().state, JobState::Pending);
    assert!(
        covered.host_status().head_up,
        "the second printer waits for its cover"
    );
    assert!(covered.printed().is_empty());

    // A day later the paper is back, and nobody has said what to do with the stopped part.
    device.reload_media();
    let printed = device.printed().len();
    manager.skew_clock(time::Duration::hours(25));
    wait_for(&stopped, JobState::Held).await;
    assert_eq!(
        elsewhere.info().await.unwrap().state,
        JobState::Pending,
        "another printer's part is not held"
    );
    covered.close_cover();
    assert_eq!(elsewhere.wait().await.unwrap().state, JobState::Completed);
    assert_eq!(
        covered.printed().len(),
        1,
        "the other printer's part printed once"
    );
    assert_eq!(other.wait().await.unwrap().state, JobState::Completed);
    assert_eq!(single.wait().await.unwrap().state, JobState::Completed);
    assert_eq!(
        device.printed().len(),
        printed + 2,
        "the other print and the label"
    );

    let expired = stopped.info().await.unwrap();
    assert_eq!(expired.state, JobState::Held);
    assert_eq!(expired.pause_reason, Some(PauseReason::Expired));
    let held = next.info().await.unwrap();
    assert_eq!(
        held.state,
        JobState::Held,
        "the next part waits for a person"
    );
    assert_eq!(held.pause_reason, Some(PauseReason::Expired));
    assert_eq!(held.labels_sent, 0);

    // A restart prints nothing by itself either.
    let id = next.id();
    manager.shutdown().await.unwrap();
    let manager = build(dir.path(), provider).await;
    manager.discover(Duration::from_millis(50)).await.unwrap();
    tokio::time::sleep(Duration::from_secs(30)).await;
    assert_eq!(device.printed().len(), printed + 2, "nothing printed");
    let next = manager.job(&id).await.unwrap();
    assert_eq!(next.info().await.unwrap().state, JobState::Held);

    // The person's release is the act that prints it, once.
    next.release().await.unwrap();
    assert_eq!(next.wait().await.unwrap().state, JobState::Completed);
    assert_eq!(device.printed().len(), printed + 3);
}
