//! The Reyin print engine: turns "print this document on that printer" into
//! bytes on a wire, and guarantees a job is never lost and never silently
//! printed twice.
//!
//! [`Manager`] owns the printer registry, the per-printer job queue, the
//! raster pipeline (document → pages → 1-bit bands → driver → transport), the
//! crash-safe journal and the event bus. Drivers and transports are injected
//! through registries; this crate never names a concrete driver or transport
//! crate.
//!
//! ```
//! # #[tokio::test(start_paused = true)]
//! # async fn doc() {
//! use reyin_core::{DocumentFormat, JobState, Language, Manager, PrintOptions, Um};
//! use reyin_driver_zpl::ZplDriver;
//! use reyin_model::testing::LoopbackTransport;
//! use reyin_model::transport::{
//!     DeviceAddress, DeviceEvent, DiscoveredDevice, Transport, TransportError, TransportInfo,
//!     TransportKind, TransportProvider, TransportTuning,
//! };
//! use std::sync::Arc;
//! use std::time::Duration;
//!
//! // A provider that always opens one shared in-memory loopback (a test
//! // double), pre-loaded with `~HS` replies that report "idle, nothing left".
//! struct Shared(std::sync::Arc<LoopbackTransport>);
//!
//! #[async_trait::async_trait]
//! impl Transport for Shared {
//!     fn info(&self) -> &TransportInfo {
//!         self.0.info()
//!     }
//!     async fn write_all(&self, buf: &[u8]) -> Result<(), TransportError> {
//!         self.0.write_all(buf).await
//!     }
//!     async fn read(&self, buf: &mut [u8], timeout: Duration) -> Result<usize, TransportError> {
//!         self.0.read(buf, timeout).await
//!     }
//!     async fn soft_reset(&self) -> Result<(), TransportError> {
//!         self.0.soft_reset().await
//!     }
//!     fn link_state(&self) -> tokio::sync::watch::Receiver<LinkState> {
//!         self.0.link_state()
//!     }
//!     async fn close(&self) -> Result<(), TransportError> {
//!         self.0.close().await
//!     }
//! }
//!
//! struct LoopbackProvider {
//!     link: std::sync::Arc<LoopbackTransport>,
//! }
//!
//! impl LoopbackProvider {
//!     fn new() -> Self {
//!         let link = std::sync::Arc::new(LoopbackTransport::new(TransportInfo {
//!             address: DeviceAddress { kind: TransportKind::Sim, address: "loop".into() },
//!             mtu: None,
//!             bidirectional: true,
//!         }));
//!         for _ in 0..64 {
//!             link.push_reply(
//!                 b"\x02030,0,0,0600,000,0,0,0,000,0,0,0\x03\r\n\
//!                   \x02001,0,0,0,0,2,4,0,00000000,1,000\x03\r\n\
//!                   \x021234,0\x03\r\n"
//!                     .to_vec(),
//!             );
//!         }
//!         Self { link }
//!     }
//! }
//!
//! #[async_trait::async_trait]
//! impl TransportProvider for LoopbackProvider {
//!     fn kind(&self) -> TransportKind {
//!         TransportKind::Sim
//!     }
//!     async fn discover(&self, _timeout: Duration) -> Result<Vec<DiscoveredDevice>, TransportError> {
//!         Ok(Vec::new())
//!     }
//!     fn watch(&self) -> futures_core::stream::BoxStream<'static, DeviceEvent> {
//!         Box::pin(futures_util::stream::pending())
//!     }
//!     async fn open(
//!         &self,
//!         _addr: &DeviceAddress,
//!         _tuning: &TransportTuning,
//!     ) -> Result<Box<dyn Transport>, TransportError> {
//!         Ok(Box::new(Shared(self.link.clone())))
//!     }
//! }
//!
//! let data_dir = std::env::temp_dir().join(format!("reyin-doc-{}", reyin_core::JobId::new()));
//! let manager = Manager::builder()
//!     .data_dir(&data_dir)
//!     .driver(Arc::new(ZplDriver))
//!     .transport(Arc::new(LoopbackProvider::new()))
//!     .build()
//!     .await
//!     .unwrap();
//!
//! let printer = manager
//!     .add_manual(
//!         DeviceAddress { kind: TransportKind::Sim, address: "loop".into() },
//!         "generic-zpl-203",
//!     )
//!     .await
//!     .unwrap();
//! let handle = manager.printer(&printer.id).await.unwrap();
//! let job = handle
//!     .submit(
//!         reyin_core::Document::Bytes {
//!             format: DocumentFormat::Raw(Language::Zpl),
//!             data: b"^XA^XZ".to_vec().into(),
//!         },
//!         PrintOptions {
//!             media_size: Some(reyin_core::MediaSize {
//!                 width: Um::from_mm(50),
//!                 length: Some(Um::from_mm(20)),
//!             }),
//!             ..Default::default()
//!         },
//!     )
//!     .await
//!     .unwrap();
//! let info = job.wait().await.unwrap();
//! assert_eq!(info.state, JobState::Completed);
//!
//! manager.shutdown().await.unwrap();
//! std::fs::remove_dir_all(&data_dir).ok();
//! # }
//! ```
#![forbid(unsafe_code)]

mod actor;
mod attempt;
pub mod batch_log;
mod bus;
#[cfg(all(test, feature = "formats"))]
mod crash_tests;
pub mod error;
#[cfg(all(test, feature = "formats"))]
mod expiry_tests;
mod identify;
mod journal;
#[cfg(feature = "render")]
mod labels;
mod manager;
mod pipeline;
#[cfg(feature = "render")]
mod preflight;
mod recovery;
mod secret;
mod submit;
mod track;
mod value_source;

pub use identify::identification_candidates;
pub use manager::{
    CounterSnapshot, Manager, ManagerBuilder, PDF_INPUT_OFF, ProviderFailure, QueueItem,
};
pub use reyin_model::device::{CandidateEvidence, IdentificationCandidate};
pub use reyin_model::document::{Document, DocumentFormat, Language};
pub use reyin_model::error::{Error, ErrorCode};
pub use reyin_model::event::{Event, JobState, PauseReason};
pub use reyin_model::ids::{JobId, PrinterId};
pub use reyin_model::media::{MediaProfile, MediaSize};
pub use reyin_model::options::{PrintOptions, ResolvedOptions};
pub use reyin_model::status::{PrinterState, PrinterStatus};
pub use reyin_model::units::Um;
/// The one rule that names the data folder, shared by the command line, the service and the
/// editor.
pub use reyin_paths as paths;
pub use reyin_profiles::Catalog;
pub use submit::{
    DiscoveryResult, Job, JobFilter, JobInfo, JobOrigin, Printer, PrinterInfo, ResumeFrom,
    SubmitRequest,
};
pub use value_source::{EntryPoint, LocalUserStart, ValueSource};

/// Resume behaviour after a fault, configurable per cause.
#[derive(Copy, Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResumePolicyDefaults {
    /// After a printer fault (media empty, cover open, …): resume printing
    /// automatically once the printer is ready, or ask first.
    pub printer_fault: ResumePolicy,
    /// After the host process restarts mid-job.
    pub host_restart: ResumePolicy,
}

impl Default for ResumePolicyDefaults {
    fn default() -> Self {
        Self {
            printer_fault: ResumePolicy::Ask,
            host_restart: ResumePolicy::Ask,
        }
    }
}

/// Whether the engine resumes by itself after a fault.
#[derive(Copy, Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ResumePolicy {
    /// Resume at the first unconfirmed label as soon as it is safe.
    Auto,
    /// Pause with a [`PauseReason`] and wait for [`Job::resume`].
    Ask,
}
