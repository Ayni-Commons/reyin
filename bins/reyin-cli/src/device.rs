//! Manager construction, printer selection and profile lookups.

use std::sync::Arc;
use std::time::Duration;

use reyin::Manager;
use reyin_profiles::Catalog;

use crate::Global;
use crate::faults;
use crate::parse::{self, usage};

/// Build a manager for this invocation.
///
/// `--sim` builds an in-process simulator with the ZPL emulator and applies any
/// `--sim-fault` scripts; otherwise every compiled driver and transport is
/// registered, optionally filtered by `--transport`.
///
/// On macOS it first checks, once per process, that Bluetooth can be used (see `reyin::bluetooth_check`),
/// because any command may discover or open a device (`jobs` discovers when the journal is
/// empty). Use [`journal_manager`] for work that registers no transport.
pub(crate) async fn manager(
    global: &Global,
    transport: Option<&str>,
) -> Result<Manager, reyin::Error> {
    let kinds = match transport {
        Some(text) => parse::parse_transport(text)?,
        None => None,
    };
    tracing::debug!(
        data_dir = %global.data_dir.display(),
        sim = global.sim,
        "building manager"
    );
    let builder = if global.sim {
        if let Some(kinds) = &kinds
            && !kinds.contains(&reyin::TransportKind::Sim)
        {
            return Err(usage("--sim provides only the sim transport"));
        }
        let provider = reyin::sim::SimProvider::new();
        let mut device =
            reyin::sim::SimDevice::new(reyin::sim::Emulator::Zpl, "zebra-zd421-203", "cli-sim");
        let faults = faults::parse_all(&global.sim_faults)?;
        if !faults.is_empty() {
            device = device.with_faults(faults);
        }
        provider.add(device);
        Manager::builder()
            .driver(Arc::new(reyin_driver_zpl::ZplDriver))
            .transport(Arc::new(provider))
    } else {
        let ble_usable = ble_usable(kinds.as_deref()).await?;
        let mut builder = Manager::builder();
        for driver in reyin::Drivers::all() {
            builder = builder.driver(driver);
        }
        for provider in reyin::Transports::all() {
            let selected = kinds
                .as_ref()
                .is_none_or(|kinds| kinds.contains(&provider.kind()));
            if selected && (ble_usable || !is_bluetooth(provider.kind())) {
                builder = builder.transport(provider);
            }
        }
        builder
    };
    // Embedders must not parse untrusted PDFs in-process. Spawn this same
    // executable as the hardened worker child.
    // Resolve lazily so an executable-path problem can only affect PDF work,
    // never every CLI command. REYIN_PDF_WORKER overrides the helper (tests and
    // embedders that ship their own worker).
    let spawn = || {
        let exe = std::env::var_os("REYIN_PDF_WORKER")
            .map(std::path::PathBuf::from)
            .or_else(|| std::env::current_exe().ok())
            .unwrap_or_default();
        let mut command = std::process::Command::new(exe);
        command.args(["--pdf-worker", "--pdf-engine", "hayro"]);
        command
    };
    // The worker is not a sandbox, so PDF
    // input stays off unless the person passes `--pdf-input`; without a backend
    // the manager refuses PDF jobs and says how to turn it on.
    let builder = if global.pdf_input {
        builder.pdf_backend(std::sync::Arc::new(reyin::pdf::worker::WorkerBackend::new(
            spawn,
        )))
    } else {
        builder
    };
    // Use the active catalog (built-in plus `<data-dir>/profiles` overrides) for
    // every profile lookup, including `add_manual`, so setup sees the same
    // profiles as `profile list`.
    builder
        .catalog(catalog(global).0)
        .data_dir(&global.data_dir)
        .build()
        .await
}

/// Both Bluetooth transports (classic and low energy) need the system's Bluetooth permission.
fn is_bluetooth(kind: reyin::TransportKind) -> bool {
    reyin::Transports::is_bluetooth(kind)
}

/// What to do with the Bluetooth providers once the check has answered.
#[derive(Debug, PartialEq, Eq)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
enum BluetoothPlan {
    /// Register them.
    Use,
    /// Leave them out and say why on stderr.
    Skip(String),
    /// Bluetooth is all that was asked for: fail with this reason.
    Refuse(String),
}

/// Whether the request involves a Bluetooth transport (no `--transport` means all of them).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn wants_bluetooth(kinds: Option<&[reyin::TransportKind]>) -> bool {
    kinds.is_none_or(|kinds| kinds.iter().any(|kind| is_bluetooth(*kind)))
}

/// Decide from the requested kinds and the check's answer (`None` means available).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn bluetooth_plan(kinds: Option<&[reyin::TransportKind]>, reason: Option<String>) -> BluetoothPlan {
    let Some(reason) = reason.filter(|_| wants_bluetooth(kinds)) else {
        return BluetoothPlan::Use;
    };
    if kinds.is_some_and(|kinds| kinds.iter().all(|kind| is_bluetooth(*kind))) {
        BluetoothPlan::Refuse(reason)
    } else {
        BluetoothPlan::Skip(reason)
    }
}

/// Whether the Bluetooth providers can be used in this invocation.
///
/// Always true off macOS. On macOS the first Bluetooth use can end the whole process (see
/// `reyin::bluetooth_check`), so it is checked in a child first. When Bluetooth is not available, a search
/// over all transports skips it with one line on stderr; a Bluetooth-only request fails with
/// the reason (exit 5).
#[cfg(target_os = "macos")]
async fn ble_usable(kinds: Option<&[reyin::TransportKind]>) -> Result<bool, reyin::Error> {
    if !wants_bluetooth(kinds) {
        return Ok(true);
    }
    match bluetooth_plan(kinds, reyin::bluetooth_check::unavailable_reason().await) {
        BluetoothPlan::Use => Ok(true),
        BluetoothPlan::Skip(reason) => {
            eprintln!("reyin: Bluetooth skipped: {reason}");
            Ok(false)
        }
        BluetoothPlan::Refuse(reason) => Err(parse::transport(format!(
            "Bluetooth is not available: {reason}"
        ))),
    }
}

#[cfg(not(target_os = "macos"))]
#[allow(clippy::unused_async)]
async fn ble_usable(_kinds: Option<&[reyin::TransportKind]>) -> Result<bool, reyin::Error> {
    Ok(true)
}

/// A manager for journal and catalog work only: it registers no transport
/// providers, so it cannot discover or probe devices. Core startup recovery for
/// queued jobs still runs, as it does for any manager.
pub(crate) async fn journal_manager(global: &Global) -> Result<Manager, reyin::Error> {
    Manager::builder()
        .catalog(catalog(global).0)
        .data_dir(&global.data_dir)
        .build()
        .await
}

/// The built-in catalog plus user overrides from `<data-dir>/profiles`.
pub(crate) fn catalog(global: &Global) -> (Catalog, Vec<reyin_profiles::ProfileIssue>) {
    let dir = global.data_dir.join("profiles");
    if dir.is_dir() {
        Catalog::with_overrides(&dir)
    } else {
        (Catalog::builtin().clone(), Vec::new())
    }
}

/// Printers known to the manager, discovering once when the journal is empty.
pub(crate) async fn ensure_printers(
    manager: &Manager,
) -> Result<Vec<reyin::PrinterInfo>, reyin::Error> {
    let mut printers = manager.printers().await;
    if printers.is_empty() {
        let _ = manager.discover(Duration::from_secs(2)).await?;
        printers = manager.printers().await;
    }
    Ok(printers)
}

/// Resolve a printer by id or name.
///
/// Returns `None` when nothing matches or several printers match, so the caller
/// reports exit 2 instead of silently printing on the wrong device.
pub(crate) fn select(
    printers: &[reyin::PrinterInfo],
    wanted: Option<&str>,
) -> Option<reyin::PrinterInfo> {
    match wanted {
        Some(want) => {
            let mut matches = printers
                .iter()
                .filter(|printer| printer.id.0 == want || printer.name == want);
            let first = matches.next().cloned();
            if matches.next().is_some() {
                return None;
            }
            first
        }
        None if printers.len() == 1 => printers.first().cloned(),
        None => None,
    }
}

/// The printer language a driver id speaks.
pub(crate) fn language_for_driver(driver: &str) -> reyin::Language {
    match driver {
        "zpl" => reyin::Language::Zpl,
        "epl" => reyin::Language::Epl,
        "tspl" => reyin::Language::Tspl,
        "cpcl" => reyin::Language::Cpcl,
        "escpos" => reyin::Language::EscPos,
        "brother-ql" | "brother-pt" => reyin::Language::BrotherRaster,
        "dymo" => reyin::Language::DymoLw,
        "niimbot" => reyin::Language::Niimbot,
        "catprinter" => reyin::Language::CatPrinter,
        other => reyin::Language::Other(other.to_string()),
    }
}

/// The language of a printer's device profile, when the profile is known.
pub(crate) fn language_for_profile(catalog: &Catalog, profile_id: &str) -> Option<reyin::Language> {
    catalog
        .device(profile_id)
        .map(|profile| language_for_driver(&profile.driver))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn printer(id: &str, name: &str) -> reyin::PrinterInfo {
        reyin::PrinterInfo {
            id: reyin::PrinterId(id.to_string()),
            name: name.to_string(),
            profile_id: "test".to_string(),
            address: reyin_model::transport::DeviceAddress {
                kind: reyin_model::transport::TransportKind::Sim,
                address: "sim".to_string(),
            },
            state: reyin::PrinterState::Idle,
            needs_setup: false,
            last_seen: None,
        }
    }

    #[test]
    fn select_requires_an_unambiguous_match() {
        let one = vec![printer("a", "Alpha")];
        assert_eq!(select(&one, None).unwrap().id.0, "a");
        assert!(select(&one, Some("Alpha")).is_some());
        let two = vec![printer("a", "Alpha"), printer("b", "Beta")];
        assert!(select(&two, None).is_none());
        assert!(select(&two, Some("a")).is_some());
        assert!(select(&two, Some("nope")).is_none());
        let duplicate_names = vec![printer("a", "Alpha"), printer("b", "Alpha")];
        assert!(select(&duplicate_names, Some("Alpha")).is_none());
    }

    #[test]
    fn language_for_driver_maps_known_drivers_and_falls_back() {
        assert!(matches!(language_for_driver("zpl"), reyin::Language::Zpl));
        assert!(matches!(
            language_for_driver("brother-pt"),
            reyin::Language::BrotherRaster
        ));
        assert!(matches!(
            language_for_driver("custom"),
            reyin::Language::Other(_)
        ));
    }

    #[test]
    fn language_for_driver_covers_every_driver() {
        for (driver, lang) in [
            ("epl", reyin::Language::Epl),
            ("tspl", reyin::Language::Tspl),
            ("cpcl", reyin::Language::Cpcl),
            ("escpos", reyin::Language::EscPos),
            ("brother-ql", reyin::Language::BrotherRaster),
            ("dymo", reyin::Language::DymoLw),
            ("niimbot", reyin::Language::Niimbot),
            ("catprinter", reyin::Language::CatPrinter),
        ] {
            assert_eq!(language_for_driver(driver), lang, "{driver}");
        }
    }

    fn reason() -> Option<String> {
        Some("off".to_owned())
    }

    #[test]
    fn all_transports_skip_bluetooth_and_go_on() {
        assert_eq!(
            bluetooth_plan(None, reason()),
            BluetoothPlan::Skip("off".into())
        );
        assert_eq!(
            bluetooth_plan(
                Some(&[reyin::TransportKind::Ble, reyin::TransportKind::Usb]),
                reason()
            ),
            BluetoothPlan::Skip("off".into())
        );
    }

    #[test]
    fn bluetooth_only_is_refused_with_the_reason() {
        assert_eq!(
            bluetooth_plan(Some(&[reyin::TransportKind::Ble]), reason()),
            BluetoothPlan::Refuse("off".into())
        );
        assert_eq!(
            bluetooth_plan(
                Some(&[reyin::TransportKind::BtClassic, reyin::TransportKind::Ble]),
                reason()
            ),
            BluetoothPlan::Refuse("off".into())
        );
    }

    #[test]
    fn other_transports_and_an_available_adapter_are_used() {
        assert_eq!(
            bluetooth_plan(
                Some(&[reyin::TransportKind::Usb, reyin::TransportKind::Tcp]),
                reason()
            ),
            BluetoothPlan::Use
        );
        assert_eq!(bluetooth_plan(None, None), BluetoothPlan::Use);
        assert_eq!(
            bluetooth_plan(Some(&[reyin::TransportKind::Ble]), None),
            BluetoothPlan::Use
        );
        assert!(!wants_bluetooth(Some(&[reyin::TransportKind::Usb])));
        assert!(wants_bluetooth(None));
    }
}
