//! Hybrid PDF backend: render with hayro, fall back to a PDFium
//! worker for documents using features hayro does not render correctly
//! (blending/soft masks/non-opaque alpha, knockout groups, colour-key masks).
//!
//! Fail-closed: a wrong/missing password is reported as EAuth (never routed
//! to PDFium), while an unsupported or unparseable document is routed to the
//! PDFium worker so it can try. Only the worker (feature `worker`) and hayro
//! (feature `hayro`) are required; the worker child runs PDFium.

use bytes::Bytes;
use std::process::Command;

use reyin_model::{Error, ErrorCode};

use crate::hayro::HayroDocument;
use crate::worker::WorkerBackend;
use crate::{PdfBackend, PdfDocument};

/// A [`PdfBackend`] that renders with hayro and falls back to a PDFium worker.
///
/// [`HybridBackend::isolated`] runs both engines in sandboxed child processes
/// and is what the daemon uses. [`HybridBackend::new`] runs hayro in the
/// calling process, which suits trusted documents and tests only.
pub struct HybridBackend {
    hayro_worker: Option<WorkerBackend>,
    worker: WorkerBackend,
}

impl HybridBackend {
    /// Create a hybrid backend that runs hayro in this process and PDFium in a
    /// worker. Takes the same command factory as
    /// [`WorkerBackend::new`](crate::worker::WorkerBackend::new).
    pub fn new(spawn: impl Fn() -> Command + Send + Sync + 'static) -> Self {
        Self {
            hayro_worker: None,
            worker: WorkerBackend::new(spawn),
        }
    }

    /// Create a hybrid backend where both engines run in child processes: the
    /// first factory starts a hayro worker, the second a PDFium worker. A
    /// document that makes the hayro worker crash, run out of time or run out of
    /// memory is refused and is never retried on PDFium.
    pub fn isolated(
        hayro_spawn: impl Fn() -> Command + Send + Sync + 'static,
        pdfium_spawn: impl Fn() -> Command + Send + Sync + 'static,
    ) -> Self {
        Self {
            hayro_worker: Some(WorkerBackend::new(hayro_spawn)),
            worker: WorkerBackend::new(pdfium_spawn),
        }
    }
}

impl PdfBackend for HybridBackend {
    fn open(&self, data: Bytes, password: Option<&str>) -> Result<Box<dyn PdfDocument>, Error> {
        if let Some(hayro_worker) = &self.hayro_worker {
            // Only a refusal that PDFium might fix is retried. A crash, a
            // timeout, a memory kill or a bad password is final: retrying a
            // document that already exhausted the host would just do it again.
            return match hayro_worker.open(data.clone(), password) {
                Ok(doc) => Ok(doc),
                Err(e)
                    if matches!(
                        e.code,
                        ErrorCode::EUnsupportedOption
                            | ErrorCode::EUnsupportedFormat
                            | ErrorCode::EInvalidDocument
                    ) =>
                {
                    self.worker.open(data, password)
                }
                Err(e) => Err(e),
            };
        }
        match HayroDocument::open(data.clone(), password) {
            Ok(doc) if !doc.needs_pdfium_fallback() => Ok(Box::new(doc) as Box<dyn PdfDocument>),
            Ok(_) => self.worker.open(data, password),
            Err(e) if e.code == ErrorCode::EAuth => Err(e),
            Err(_) => self.worker.open(data, password),
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use reyin_fixtures::input;

    fn pdf_with_transparency() -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"%PDF-1.4\n");
        let mut offs = Vec::new();
        offs.push(out.len());
        out.extend_from_slice(b"1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n");
        offs.push(out.len());
        out.extend_from_slice(b"2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj\n");
        offs.push(out.len());
        out.extend_from_slice(b"3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources << /ExtGState << /GS1 5 0 R >> >> /Contents 4 0 R >> endobj\n");
        let stream = b"q /GS1 gs 0 0 100 100 re f Q\n";
        offs.push(out.len());
        out.extend_from_slice(
            format!("4 0 obj << /Length {} >> stream\n", stream.len()).as_bytes(),
        );
        out.extend_from_slice(stream);
        out.extend_from_slice(b"endstream endobj\n");
        offs.push(out.len());
        out.extend_from_slice(b"5 0 obj << /Type /ExtGState /ca 0.5 >> endobj\n");
        let xref = out.len();
        out.extend_from_slice(b"xref\n0 6\n0000000000 65535 f \n");
        for o in &offs {
            out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!("trailer << /Size 6 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").as_bytes(),
        );
        out
    }

    #[test]
    fn plain_document_uses_hayro_without_spawning_worker() {
        let backend = HybridBackend::new(|| Command::new("/definitely/not/a/worker"));
        let doc = backend
            .open(Bytes::from(input("vector_2x1in.pdf")), None)
            .expect("plain document must not fall back");
        assert_eq!(doc.page_count(), 1);
    }

    #[test]
    fn transparency_document_routes_to_worker() {
        let backend = HybridBackend::new(|| Command::new("/definitely/not/a/worker"));
        let err = match backend.open(Bytes::from(pdf_with_transparency()), None) {
            Ok(_) => panic!("transparency document must fall back to the worker"),
            Err(e) => e,
        };
        assert_eq!(err.code, ErrorCode::EInternal);
    }
}
