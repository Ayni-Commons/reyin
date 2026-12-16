//! Public Rust entry point for Reyin drivers and the print engine.
//!
//! Enabled features determine the registrations; providers are lazy until built.
//! ```
//! let _builder = reyin::manager();
//! let _drivers = reyin::Drivers::all();
//! let choices = reyin::identification_candidates(
//!     &reyin::transport::DeviceIds::default(), reyin::Catalog::builtin());
//! assert!(!choices.is_empty());
//! ```
#![forbid(unsafe_code)]

pub use reyin_core::{
    CandidateEvidence, Catalog, DiscoveryResult, IdentificationCandidate, Job, JobFilter, JobInfo,
    JobOrigin, Manager, ManagerBuilder, Printer, PrinterInfo, ProviderFailure, ResumeFrom,
    ResumePolicy, ResumePolicyDefaults, SubmitRequest, identification_candidates,
};
#[cfg(feature = "data")]
pub use reyin_data as data;
pub use reyin_model::options::Roll;
pub use reyin_model::prelude::*;
pub use reyin_model::*;
#[cfg(feature = "pdf")]
pub use reyin_pdf as pdf;
#[cfg(feature = "qr")]
pub use reyin_qr as qr;
#[cfg(feature = "render")]
pub use reyin_render as render;
#[cfg(feature = "sim")]
pub use reyin_sim as sim;
#[cfg(feature = "sync")]
pub use reyin_sync as sync;
#[cfg(feature = "templates")]
pub use reyin_templates as templates;
#[cfg(feature = "flow")]
pub mod automation;
#[cfg(feature = "batch")]
pub mod batch;
#[cfg(feature = "blocking")]
pub mod blocking;
#[cfg(all(feature = "bluetooth-check", target_os = "macos"))]
pub mod bluetooth_check;
#[cfg(feature = "control-client")]
pub mod control;
#[cfg(feature = "ipp-server")]
pub mod ipp;

/// Construct a core builder with every enabled concrete driver and transport.
/// Building it starts provider supervision; use an injected `Manager::builder()`
/// with only simulator transports in tests and demos.
pub fn manager() -> ManagerBuilder {
    manager_with(true)
}

/// Like [`manager`], and with `bluetooth` false it leaves out both Bluetooth transports (for a
/// host that found Bluetooth unusable; see `bluetooth_check` on macOS).
pub fn manager_with(bluetooth: bool) -> ManagerBuilder {
    let mut builder = Manager::builder();
    for driver in Drivers::all() {
        builder = builder.driver(driver);
    }
    for provider in Transports::all() {
        if bluetooth || !Transports::is_bluetooth(provider.kind()) {
            builder = builder.transport(provider);
        }
    }
    builder
}

/// Enabled, implemented driver registrations in deterministic order.
pub struct Drivers;
impl Drivers {
    /// Construct each enabled P0/P1 driver, without touching printers.
    #[allow(unused_mut, clippy::vec_init_then_push)]
    pub fn all() -> Vec<std::sync::Arc<dyn Driver>> {
        let mut drivers: Vec<std::sync::Arc<dyn Driver>> = Vec::new();
        #[cfg(feature = "drivers-zpl")]
        drivers.push(std::sync::Arc::new(reyin_driver_zpl::ZplDriver));
        #[cfg(feature = "drivers-tspl")]
        drivers.push(std::sync::Arc::new(reyin_driver_tspl::TsplDriver));
        #[cfg(feature = "drivers-escpos")]
        drivers.push(std::sync::Arc::new(reyin_driver_escpos::EscPosDriver));
        #[cfg(feature = "drivers-brother")]
        drivers.push(std::sync::Arc::new(
            reyin_driver_brother_ql::BrotherQlDriver,
        ));
        #[cfg(feature = "drivers-dymo")]
        drivers.push(std::sync::Arc::new(reyin_driver_dymo::DymoDriver));
        #[cfg(feature = "drivers-epl")]
        drivers.push(std::sync::Arc::new(reyin_driver_epl::EplDriver));
        #[cfg(feature = "drivers-cpcl")]
        drivers.push(std::sync::Arc::new(reyin_driver_cpcl::CpclDriver));
        #[cfg(feature = "drivers-niimbot")]
        drivers.push(std::sync::Arc::new(reyin_driver_niimbot::NiimbotDriver));
        #[cfg(feature = "drivers-brother-pt")]
        drivers.push(std::sync::Arc::new(
            reyin_driver_brother_pt::BrotherPtDriver,
        ));
        drivers
    }
}

/// Enabled concrete providers. Construction does not enumerate devices.
pub struct Transports;
impl Transports {
    /// Whether `kind` is one of the two Bluetooth transports, which need the system's Bluetooth
    /// permission (classic and low energy).
    pub fn is_bluetooth(kind: TransportKind) -> bool {
        matches!(kind, TransportKind::BtClassic | TransportKind::Ble)
    }

    /// Construct providers available on this platform. Mobile BLE hosts inject
    /// their host backend into a core builder instead of using a desktop backend.
    #[allow(unused_mut, clippy::vec_init_then_push)]
    pub fn all() -> Vec<std::sync::Arc<dyn TransportProvider>> {
        let mut providers: Vec<std::sync::Arc<dyn TransportProvider>> = Vec::new();
        #[cfg(feature = "usb")]
        providers.push(std::sync::Arc::new(reyin_transport_usb::UsbProvider::new()));
        #[cfg(feature = "bluetooth")]
        providers.push(std::sync::Arc::new(
            reyin_transport_bt_classic::BtClassicProvider::new(),
        ));
        #[cfg(all(
            feature = "bluetooth",
            any(target_os = "linux", target_os = "macos", windows)
        ))]
        providers.push(std::sync::Arc::new(reyin_transport_ble::BleProvider::new()));
        #[cfg(feature = "tcp")]
        providers.push(std::sync::Arc::new(reyin_transport_tcp::TcpProvider::new()));
        #[cfg(feature = "sim")]
        providers.push(std::sync::Arc::new(reyin_sim::SimProvider::new()));
        providers
    }
}
