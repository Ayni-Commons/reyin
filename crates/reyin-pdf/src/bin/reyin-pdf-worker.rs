//! The `reyin-pdf-worker` child process: serves PDF rendering over stdin/
//! stdout so a parent can isolate PDFium from its own address space.
//!
//! `reyind --pdf-worker` will embed the same [`reyin_pdf::worker::run`]
//! loop.

use reyin_pdf::pdfium::PdfiumBackend;
use reyin_pdf::worker::run;

fn main() {
    // Only lengths and hashes are ever appropriate for logs; the worker logs
    // nothing at all by default.
    let backend = PdfiumBackend::new();
    if let Err(e) = run(&backend) {
        eprintln!("reyin-pdf-worker: {e}");
        std::process::exit(1);
    }
}
