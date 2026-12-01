//! Two managers on one data directory would each resume the same queued jobs
//! and print them twice, so the second one is refused.
#![allow(clippy::unwrap_used)]

use std::time::{Duration, Instant};

use reyin_core::{ErrorCode, Manager};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_manager_on_the_same_directory_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let first = Manager::builder()
        .data_dir(dir.path())
        .build()
        .await
        .unwrap();
    let started = Instant::now();
    let second = Manager::builder().data_dir(dir.path()).build().await;
    let error = second.err().expect("the directory is in use");
    assert_eq!(error.code, ErrorCode::EJournal, "{error}");
    assert!(
        error.message.contains("another reyin manager"),
        "{}",
        error.message
    );
    assert!(
        started.elapsed() >= Duration::from_millis(1500)
            && started.elapsed() < Duration::from_secs(8),
        "the refusal waits about 2 s for a manager that is just closing, then gives up: {:?}",
        started.elapsed()
    );
    // A different directory is unaffected.
    let other = tempfile::tempdir().unwrap();
    Manager::builder()
        .data_dir(other.path())
        .build()
        .await
        .unwrap();
    drop(first);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_directory_is_usable_again_after_the_first_manager_goes_away() {
    let dir = tempfile::tempdir().unwrap();
    let first = Manager::builder()
        .data_dir(dir.path())
        .build()
        .await
        .unwrap();
    first.shutdown().await.unwrap();
    // The journal thread ends a moment after the last handle drops; opening
    // waits for it instead of failing.
    Manager::builder()
        .data_dir(dir.path())
        .build()
        .await
        .expect("the lock was released");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dropping_a_manager_with_a_watching_provider_frees_the_directory() {
    // The discovery loop used to hold the manager for as long as a provider kept
    // watching, so a dropped manager never released its journal.
    let dir = tempfile::tempdir().unwrap();
    let provider = reyin_sim::SimProvider::new();
    let first = Manager::builder()
        .data_dir(dir.path())
        .transport(std::sync::Arc::new(provider.clone()))
        .build()
        .await
        .unwrap();
    drop(first);
    Manager::builder()
        .data_dir(dir.path())
        .transport(std::sync::Arc::new(provider))
        .build()
        .await
        .expect("a dropped manager releases the directory");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stale_printer_handle_cannot_restart_work_after_shutdown() {
    // After `shutdown` the directory belongs to whoever opens it next; a handle
    // kept from the old manager must not spawn an actor and resume its jobs.
    let dir = tempfile::tempdir().unwrap();
    let provider = reyin_sim::SimProvider::new();
    let device =
        reyin_sim::SimDevice::new(reyin_sim::Emulator::Zpl, "zebra-zd421-203", "stale-handle");
    provider.add(device.clone());
    let manager = Manager::builder()
        .data_dir(dir.path())
        .driver(std::sync::Arc::new(reyin_driver_zpl::ZplDriver))
        .transport(std::sync::Arc::new(provider))
        .build()
        .await
        .unwrap();
    let info = manager
        .add_manual(device.discovered().address, "zebra-zd421-203")
        .await
        .unwrap();
    let printer = manager.printer(&info.id).await.unwrap();
    manager.shutdown().await.unwrap();
    let error = printer
        .status()
        .await
        .expect_err("the manager is shut down");
    assert!(error.message.contains("shut down"), "{}", error.message);
}
