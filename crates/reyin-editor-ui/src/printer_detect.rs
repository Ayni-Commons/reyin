//! Detect the connected printer at startup and remember it, so the Presets
//! browser can order its suggestions by the detected printer's width.
//!
//! On the desktop the app scans USB once when it opens (no network, so it never
//! contacts an address a stranger advertised; no Bluetooth, so no permission prompt). The scan itself touches the transports
//! (through the simulator in tests); the width math is pure and unit tested.

use dioxus::prelude::*;

/// The connected printer found at startup, if any (desktop only).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DetectedPrinter {
    /// The device profile id the printer was matched to (the catalogue key).
    pub(crate) profile_id: String,
    /// "Vendor Model".
    pub(crate) name: String,
    /// Printable width in micrometres.
    pub(crate) width_um: i32,
    /// Resolution in dots per inch.
    pub(crate) dpi: u16,
}

/// The printer the startup scan found (desktop only).
pub(crate) static DETECTED_PRINTER: GlobalSignal<Option<DetectedPrinter>> = Signal::global(|| None);

/// The printable width in micrometres from a print head and its resolution.
#[cfg_attr(not(feature = "desktop"), allow(dead_code))]
pub(crate) fn printable_width_um(max_width_dots: u32, dpi: u16) -> i32 {
    let dpi = dpi.max(1);
    let mm = f64::from(max_width_dots) / f64::from(dpi) * 25.4;
    (mm * 1000.0).round() as i32
}

/// Build a DetectedPrinter from a discovered entry and its device profile.
#[cfg(feature = "desktop")]
pub(crate) fn from_entry(entry: &crate::printer_picker::PrinterEntry) -> Option<DetectedPrinter> {
    if entry.needs_setup || entry.profile_id.is_empty() {
        return None;
    }
    let profile = reyin_profiles::Catalog::builtin().device(&entry.profile_id)?;
    let dpi = profile
        .media
        .resolutions
        .first()
        .map_or(203, |d| d.x.max(1));
    Some(DetectedPrinter {
        profile_id: entry.profile_id.clone(),
        name: format!("{} {}", profile.vendor, profile.model),
        width_um: printable_width_um(profile.media.max_width_dots, dpi),
        dpi,
    })
}

/// Start the one-off startup scan. Never blocks the UI; a failed or empty scan
/// simply leaves the suggestion empty. Tests skip it so they never touch real
/// transports.
#[cfg(feature = "desktop")]
pub(crate) fn detect_on_open() {
    if cfg!(test) {
        return;
    }
    // Counted like every other search, so a print never overlaps it.
    let running = crate::print::wire::SearchInFlight::start();
    spawn(async move {
        // USB only: a network scan can probe addresses a stranger advertised, which
        // must never happen just because the app was opened. The Print screen
        // still scans the network when the user asks for it.
        let found = tokio::task::spawn_blocking(move || {
            let _running = running;
            let usb_only = crate::real_print::transports(false)
                .into_iter()
                .filter(|t| t.kind() == reyin::TransportKind::Usb)
                .collect();
            crate::real_print::discover_with(usb_only)
        })
        .await
        .map_err(|e| e.to_string())
        .and_then(|r| r)
        .unwrap_or_default();
        if let Some(detected) = found.iter().find_map(from_entry) {
            *DETECTED_PRINTER.write() = Some(detected);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn printable_width_converts_dots_and_dpi_to_micrometres() {
        // 203 dots at 203 dpi is exactly one inch (25.4 mm).
        assert_eq!(printable_width_um(203, 203), 25_400);
        assert_eq!(printable_width_um(406, 203), 50_800);
        assert_eq!(printable_width_um(300, 300), 25_400);
        // A zero dpi is clamped, never divides by zero.
        assert!(printable_width_um(832, 0) > 0);
    }
}
