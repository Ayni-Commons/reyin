//! Isolation-boundary tests for the accepted residual AR-1.
//!
//! These tests pin what the PDF worker actually guarantees, so the recorded
//! acceptance cannot drift into a stronger claim: one short-lived child per
//! open document, a crashed child contained as a typed error with a fresh
//! child for the next document, and the drop watchdog that kills a child which
//! ignores the close handshake.
//!
//! They do not need PDFium: the protocol child is a script/test-binary double.

#![cfg(feature = "worker")]
#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use bytes::Bytes;
// Only the tests whose child is a shell script use it; those are Unix only.
#[cfg(unix)]
use reyin_model::ErrorCode;
use reyin_pdf::PdfBackend;
use reyin_pdf::worker::WorkerBackend;

fn fake_pdf() -> Bytes {
    Bytes::from_static(b"%not a real pdf; the child never parses it here")
}

#[test]
fn worker_is_spawned_per_document() {
    // A command that exits immediately: we only care that the backend asks for
    // one fresh child per open, never reusing a document's child.
    let spawns = Arc::new(AtomicUsize::new(0));
    let counter = spawns.clone();
    let backend = WorkerBackend::new(move || {
        counter.fetch_add(1, Ordering::SeqCst);
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command.arg("--list");
        command
    });

    // The double is not a PDF worker, so both opens fail; the spawn count is
    // the contract under test.
    assert!(backend.open(fake_pdf(), None).is_err());
    assert!(backend.open(fake_pdf(), None).is_err());
    assert_eq!(
        spawns.load(Ordering::SeqCst),
        2,
        "each open document must get its own child process"
    );
}

#[cfg(unix)]
fn write_fake_worker(dir: &std::path::Path, reply_then_exit: bool) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let path = dir.join("fake-worker.sh");
    let body = if reply_then_exit {
        // Reply to the Open frame (frame length 5, status 0, page_count 1),
        // then exit: the parent's next request hits a closed pipe, which is the
        // crash this test contains.
        "#!/bin/sh\nprintf '\\005\\000\\000\\000\\000\\001\\000\\000\\000'\nexit 0\n"
    } else {
        // Exit without replying: open must report a typed transport error.
        "#!/bin/sh\nexit 0\n"
    };
    std::fs::write(&path, body).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[cfg(unix)]
#[test]
fn crashed_child_is_contained_and_next_document_is_fresh() {
    let dir = std::env::temp_dir().join(format!("reyin-pdf-ar1-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let script = write_fake_worker(&dir, true);
    let spawns = Arc::new(AtomicUsize::new(0));
    let counter = spawns.clone();
    let backend = WorkerBackend::new(move || {
        counter.fetch_add(1, Ordering::SeqCst);
        std::process::Command::new(&script)
    });

    let doc = backend.open(fake_pdf(), None).unwrap();
    assert_eq!(doc.page_count(), 1);
    // The child already exited after the Open reply.
    let err = doc.page_size_pt(0).unwrap_err();
    assert!(
        matches!(
            err.code,
            ErrorCode::ETransportPipe | ErrorCode::ETransportGone
        ),
        "a crashed child must surface a transport error, got {:?}",
        err.code
    );
    drop(doc);

    // Crash containment: the failed document must not poison later work.
    let fresh = backend.open(fake_pdf(), None).unwrap();
    assert_eq!(fresh.page_count(), 1);
    assert_eq!(
        spawns.load(Ordering::SeqCst),
        2,
        "the document after a crash must get a fresh child"
    );
    let _ = fresh.page_size_pt(0);
    drop(fresh);

    std::fs::remove_dir_all(&dir).ok();
}

#[cfg(unix)]
#[test]
fn child_that_never_replies_surfaces_a_typed_error() {
    let dir = std::env::temp_dir().join(format!("reyin-pdf-ar1-silent-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let script = write_fake_worker(&dir, false);
    let backend = WorkerBackend::new(move || std::process::Command::new(&script));
    let err = match backend.open(fake_pdf(), None) {
        Ok(_) => panic!("a child that exits without replying must fail open"),
        Err(e) => e,
    };
    assert!(
        matches!(
            err.code,
            ErrorCode::ETransportPipe | ErrorCode::ETransportGone | ErrorCode::EInternal
        ),
        "unexpected error code {:?}",
        err.code
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[cfg(unix)]
#[test]
fn drop_kills_a_stubborn_child_after_the_watchdog() {
    use std::time::{Duration, Instant};

    let dir = std::env::temp_dir().join(format!("reyin-pdf-ar1-stubborn-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let pidfile = dir.join("child.pid");
    let script = dir.join("stubborn-worker.sh");
    {
        use std::os::unix::fs::PermissionsExt;
        // Reply to Open, publish the PID, then ignore the close handshake and
        // sleep well past the 2 s watchdog. `exec` keeps the published PID equal
        // to the process the parent kills.
        std::fs::write(
            &script,
            "#!/bin/sh\nprintf '\\005\\000\\000\\000\\000\\001\\000\\000\\000'\necho $$ > \"$1\"\nexec sleep 30\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let script_for_spawn = script.clone();
    let pidfile_for_spawn = pidfile.clone();
    let backend = WorkerBackend::new(move || {
        let mut command = std::process::Command::new(&script_for_spawn);
        command.arg(&pidfile_for_spawn);
        command
    });

    let doc = backend.open(fake_pdf(), None).unwrap();
    assert_eq!(doc.page_count(), 1);
    let deadline = Instant::now() + Duration::from_secs(2);
    // The shell creates the file before it writes the PID, so wait for a complete line.
    let mut content = String::new();
    while !content.ends_with('\n') && Instant::now() < deadline {
        content = std::fs::read_to_string(&pidfile).unwrap_or_default();
        if !content.ends_with('\n') {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    let pid = content.trim().to_owned();
    assert!(!pid.is_empty(), "the test child must publish its PID");

    let started = Instant::now();
    drop(doc);
    let elapsed = started.elapsed();
    // Lower bound: the child ignores the close handshake, so Drop must spend
    // the 2 s watchdog grace before escalating. An implementation that killed
    // immediately would still pass the upper bound but not this one.
    assert!(
        elapsed >= Duration::from_millis(1500),
        "drop must wait out the watchdog before killing, took {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(5),
        "drop must not block past the 2 s watchdog plus slack, took {elapsed:?}"
    );
    let status = std::process::Command::new("kill")
        .args(["-0", &pid])
        .status()
        .expect("the test needs a working kill command to check child liveness");
    assert!(
        !status.success(),
        "drop must kill the direct worker child after the watchdog (pid {pid})"
    );
    std::fs::remove_dir_all(&dir).ok();
}
