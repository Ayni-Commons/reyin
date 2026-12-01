//! End-to-end worker isolation: spawn the `reyin-pdf-worker` binary, render
//! through it and compare against in-process PDFium output.

#![cfg(all(feature = "worker", feature = "pdfium"))]
#![allow(clippy::unwrap_used)]

use bytes::Bytes;
use reyin_model::units::Dpi;
use reyin_pdf::worker::WorkerBackend;
use reyin_pdf::{PdfBackend, pdfium::PdfiumBackend};

/// False when no PDFium library can be loaded. Each test skips itself so the
/// rest of the file still runs; an exit here would abort the whole test binary
/// and could report this file green without running its later tests.
fn pdfium_available() -> bool {
    if PdfiumBackend::new().is_available() {
        return true;
    }
    eprintln!("SKIP: no PDFium library available (set REYIN_PDFIUM_PATH)");
    false
}

fn worker_command() -> std::process::Command {
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_reyin-pdf-worker"));
    cmd.stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped());
    cmd
}

#[test]
fn worker_renders_like_in_process() {
    if !pdfium_available() {
        return;
    }
    let direct = PdfiumBackend::new();
    let worker = WorkerBackend::new(worker_command);
    let data = Bytes::from(reyin_fixtures::input("raster_2pages_4x6in.pdf"));

    let mut in_doc = direct.open(data.clone(), None).unwrap();
    let mut out_doc = worker.open(data, None).unwrap();
    assert_eq!(out_doc.page_count(), 2);
    assert_eq!(
        out_doc.page_size_pt(1).unwrap(),
        in_doc.page_size_pt(1).unwrap()
    );

    let dpi = Dpi::square(300);
    let (w_pt, h_pt) = in_doc.page_size_pt(0).unwrap();
    let w = (f64::from(w_pt) * 300.0 / 72.0).round() as usize;
    let _h = (f64::from(h_pt) * 300.0 / 72.0).round() as usize;
    let mut want = vec![0u8; w * 64];
    in_doc.render_band(0, dpi, 256, 64, &mut want).unwrap();
    let mut got = vec![0u8; w * 64];
    out_doc.render_band(0, dpi, 256, 64, &mut got).unwrap();
    // Same library and flags behind the pipe: bytes must match exactly.
    assert_eq!(want, got);
}

#[test]
fn worker_survives_malformed_pdf() {
    if !pdfium_available() {
        return;
    }
    let worker = WorkerBackend::new(worker_command);
    let err = match worker.open(
        Bytes::from(reyin_fixtures::input("hostile/not_a_pdf.pdf")),
        None,
    ) {
        Ok(_) => panic!("malformed PDF must be rejected"),
        Err(e) => e,
    };
    assert_eq!(err.code, reyin_model::ErrorCode::EInvalidDocument);
}

#[test]
fn worker_reports_password_errors() {
    if !pdfium_available() {
        return;
    }
    let worker = WorkerBackend::new(worker_command);
    let data = Bytes::from(
        std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/encrypted_user_pw.pdf"
        ))
        .unwrap(),
    );
    let err = match worker.open(data.clone(), None) {
        Ok(_) => panic!("encrypted PDF must require a password"),
        Err(e) => e,
    };
    assert_eq!(err.code, reyin_model::ErrorCode::EAuth);
    let doc = worker.open(data, Some("reyin")).unwrap();
    assert_eq!(doc.page_count(), 1);
}
