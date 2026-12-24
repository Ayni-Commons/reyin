//! The pure print path: a rendered label (PNG) in, the printer's bytes out.
//!
//! The browser has no `reyin-core` (no filesystem, threads or SQLite there), so
//! this repeats the part of its pipeline that is pure: resolve the options for
//! the device profile, fit and dither the label into 1-bit bands, and let the
//! profile's driver encode them. It is the same code the engine runs (the
//! `reyin-formats` fitter and ditherer and the driver's `JobEncoder`), so the
//! bytes equal what the desktop app sends for the same label (a test checks).
//! Only the TSPL driver is wired in so far.

#![allow(
    dead_code,
    reason = "the Print screen starts using this in the next slice"
)]

use std::io::Cursor;

use reyin_driver_tspl::TsplDriver;
use reyin_model::capabilities::{Capabilities, IntRange};
use reyin_model::device::DeviceProfile;
use reyin_model::driver::Driver;
use reyin_model::ids::JobId;
use reyin_model::media::MediaSize;
use reyin_model::options::{Dither, PrintOptions, ResolvedOptions, Scaling};
use reyin_model::raster::{JobSetup, PageSetup, RasterBand};
use reyin_model::transport::DeviceIds;
use reyin_model::units::{Dots, Dpi, Um};
use reyin_profiles::Catalog;

use crate::print_tab::Adjust;

/// Rows per band (the engine's value; the bytes depend on it).
const BAND_ROWS: u32 = 128;
/// Largest page the engine accepts, in dots.
const MAX_PAGE_DOTS: u128 = 100_000_000;
/// Match score from which a profile is chosen without asking the user.
const SURE_SCORE: u8 = 60;

/// Whether a driver id can be run in the browser yet.
pub(crate) fn driver_supported(id: &str) -> bool {
    id == TsplDriver.id()
}

/// The USB ids of every printer whose driver runs in the browser: the filters
/// for the browser's device dialog.
pub(crate) fn usb_filters() -> Vec<(u16, u16)> {
    let mut ids: Vec<(u16, u16)> = Catalog::builtin()
        .devices()
        .filter(|p| driver_supported(&p.driver))
        .flat_map(|p| p.match_rules.usb.iter().map(|m| (m.vid, m.pid)))
        .collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}

/// The device profile for a USB device, when it is identified for sure and its
/// driver runs in the browser.
pub(crate) fn profile_for_usb(
    vid: u16,
    pid: u16,
    product: Option<&str>,
    manufacturer: Option<&str>,
) -> Option<&'static DeviceProfile> {
    sure_profile(&DeviceIds {
        usb_vid: Some(vid),
        usb_pid: Some(pid),
        usb_product: product.map(str::to_string),
        usb_manufacturer: manufacturer.map(str::to_string),
        ..Default::default()
    })
}

/// The profile of the best match when it is sure (a USB id, or a Bluetooth name), as the desktop
/// app takes it; unusable here if its driver is not wired in.
pub(crate) fn sure_profile(ids: &DeviceIds) -> Option<&'static DeviceProfile> {
    Catalog::builtin()
        .match_device(ids)
        .into_iter()
        .next()
        .filter(|m| m.score >= SURE_SCORE && driver_supported(&m.profile.driver))
        .map(|m| m.profile)
}

/// Marks a printer choice made through the browser's USB dialog; the profile id follows.
pub(crate) const USB_CHOICE: &str = "usb|";

/// The Print screen's printer choice for a USB printer with this profile.
pub(crate) fn usb_choice(profile: &DeviceProfile) -> String {
    format!("{USB_CHOICE}{}", profile.id)
}

/// Marks a printer choice made by looking for Bluetooth printers (the phone app): the profile
/// id, a `|` and the printer's Bluetooth id follow. The choice is the one place that id is kept.
pub(crate) const BLE_CHOICE: &str = "ble|";

/// The Print screen's printer choice for a Bluetooth printer.
pub(crate) fn ble_choice(profile: &DeviceProfile, id: &str) -> String {
    format!("{BLE_CHOICE}{}|{id}", profile.id)
}

/// The Bluetooth id in a Bluetooth printer choice.
pub(crate) fn ble_id_of_choice(choice: &str) -> Option<&str> {
    choice
        .strip_prefix(BLE_CHOICE)?
        .split_once('|')
        .map(|(_, id)| id)
}

/// Marks a printer choice made by typing a network printer's address (the phone app): the
/// profile id, a `|` and the `host:port` the app writes ([`crate::network_printer::host_port`])
/// follow. The choice is the one place that address is kept.
pub(crate) const TCP_CHOICE: &str = "tcp|";

/// The Print screen's printer choice for a network printer at `address` (`host:port`).
pub(crate) fn tcp_choice(profile: &DeviceProfile, address: &str) -> String {
    format!("{TCP_CHOICE}{}|{address}", profile.id)
}

/// The `host:port` in a network printer choice. Not judged here: whoever sends with it judges it
/// ([`crate::network_printer::stored_destination`]).
pub(crate) fn tcp_address_of_choice(choice: &str) -> Option<&str> {
    choice
        .strip_prefix(TCP_CHOICE)?
        .split_once('|')
        .map(|(_, address)| address)
        .filter(|address| !address.is_empty())
}

/// The device profile of a USB, Bluetooth or network printer choice, when the choice is one
/// and the profile still exists and runs here.
pub(crate) fn profile_of_choice(choice: &str) -> Option<&'static DeviceProfile> {
    let id = if let Some(rest) = choice.strip_prefix(BLE_CHOICE) {
        // A Bluetooth choice without its printer id names no printer.
        rest.split_once('|')?.0
    } else if let Some(rest) = choice.strip_prefix(TCP_CHOICE) {
        // Nor does a network choice without its address.
        let (id, address) = rest.split_once('|')?;
        (!address.is_empty()).then_some(id)?
    } else {
        choice.strip_prefix(USB_CHOICE)?
    };
    Catalog::builtin()
        .device(id)
        .filter(|p| driver_supported(&p.driver))
}

/// The resolution of a profile's printer, when it has exactly one.
pub(crate) fn profile_dpi(profile: &DeviceProfile) -> Option<u16> {
    match profile.media.resolutions.as_slice() {
        [only] => Some(only.x),
        _ => None,
    }
}

/// The extra feed after the label: only with a tear-offset range, clamped to it.
pub(crate) fn tear_offset(caps: &Capabilities, adjust: Adjust) -> Option<Um> {
    caps.tear_offset
        .map(|range| adjust.extra_feed_um.clamp(range.min, range.max))
        .filter(|um| *um > 0)
        .map(Um)
}

/// The (left, top) image offsets to send: none unless the printer reports a
/// media-offset range (it refuses the job otherwise), nothing for a zero shift,
/// and a requested shift clamped to the range.
pub(crate) fn image_shift(range: Option<IntRange>, adjust: Adjust) -> (Option<Um>, Option<Um>) {
    let Some(range) = range else {
        return (None, None);
    };
    let one = |v: i32| (v != 0).then(|| Um(v.clamp(range.min, range.max.max(range.min))));
    (one(adjust.shift_right_um), one(adjust.shift_down_um))
}

fn err(text: impl std::fmt::Display) -> String {
    text.to_string()
}

/// The options the engine resolves for this label on this printer.
fn resolve_options(
    driver: &dyn Driver,
    profile: &DeviceProfile,
    width_um: i32,
    length_um: i32,
    adjust: Adjust,
) -> Result<ResolvedOptions, String> {
    let caps = driver.capabilities(profile);
    let (media_left_offset, media_top_offset) = image_shift(caps.media_offset, adjust);
    PrintOptions {
        media_size: Some(MediaSize {
            width: Um(width_um),
            length: (length_um > 0).then_some(Um(length_um)),
        }),
        tear_offset: tear_offset(&caps, adjust),
        media_left_offset,
        media_top_offset,
        ..Default::default()
    }
    .resolve(&caps)
    .map_err(|violations| {
        violations
            .iter()
            .map(|v| format!("{}: {} (allowed: {})", v.field, v.value, v.allowed))
            .collect::<Vec<_>>()
            .join("; ")
    })
}

/// Page length in dots for continuous stock (the engine's `continuous_length`).
fn continuous_length(
    content_px: (u32, u32),
    content_dpi: Dpi,
    width_dots: u32,
    target_dpi: Dpi,
    scaling: Scaling,
) -> Result<u32, String> {
    let (w_px, h_px) = content_px;
    if w_px == 0 || h_px == 0 {
        return Err(err("continuous media needs content with a size"));
    }
    if content_dpi.x == 0 || content_dpi.y == 0 {
        return Err(err("document claims a zero resolution"));
    }
    let ew = f64::from(w_px) * f64::from(target_dpi.x) / f64::from(content_dpi.x);
    let eh = f64::from(h_px) * f64::from(target_dpi.y) / f64::from(content_dpi.y);
    let length = match scaling {
        Scaling::None => eh,
        Scaling::Auto => {
            if ew <= 0.0 {
                return Err(err("content width is zero at the target dpi"));
            }
            eh.min(eh * (f64::from(width_dots) / ew))
        }
        Scaling::Fit | Scaling::Fill => {
            if ew <= 0.0 {
                return Err(err("content width is zero at the target dpi"));
            }
            eh * (f64::from(width_dots) / ew)
        }
    };
    if !length.is_finite() || length <= 0.0 {
        return Err(err("derived page length is not positive"));
    }
    if length >= f64::from(u32::MAX) {
        return Err(err("derived page length overflows"));
    }
    Ok(length.round().max(1.0) as u32)
}

fn map_scaling(s: Scaling) -> reyin_formats::Scaling {
    match s {
        Scaling::None => reyin_formats::Scaling::None,
        Scaling::Fit => reyin_formats::Scaling::Fit,
        Scaling::Fill => reyin_formats::Scaling::Fill,
        Scaling::Auto => reyin_formats::Scaling::Auto,
    }
}

fn map_dither(d: Dither) -> reyin_formats::Dither {
    match d {
        Dither::Threshold { level } => reyin_formats::Dither::Threshold { level },
        Dither::Ordered => reyin_formats::Dither::Ordered,
        Dither::FloydSteinberg => reyin_formats::Dither::FloydSteinberg,
        Dither::Atkinson => reyin_formats::Dither::Atkinson,
    }
}

/// Encode one label (a PNG) for the printer `profile`; `length_um` 0 means
/// continuous stock. The result is everything to write to the printer for one
/// copy: the same bytes `reyin-core` produces for the same label.
pub(crate) fn encode_label(
    profile: &DeviceProfile,
    png: &[u8],
    width_um: i32,
    length_um: i32,
    adjust: Adjust,
) -> Result<Vec<u8>, String> {
    if !driver_supported(&profile.driver) {
        return Err(format!(
            "the browser cannot drive {} printers yet",
            profile.driver
        ));
    }
    let driver = TsplDriver;
    let options = resolve_options(&driver, profile, width_um, length_um, adjust)?;
    let printable = driver
        .printable_width(profile, &options)
        .map_err(|e| e.to_string())?;
    if printable.0 == 0 {
        return Err(err("the label has no printable width"));
    }
    let mut source =
        reyin_formats::png(Cursor::new(png.to_vec()), reyin_formats::Limits::default())
            .map_err(|e| e.to_string())?;
    let src_page = source
        .next_page()
        .map_err(|e| e.to_string())?
        .ok_or_else(|| err("the label image has no page"))?;

    let dpi = options.resolution;
    let width = printable.0;
    let length = match options.media_size.length {
        Some(len) => {
            let dots = len.to_dots(dpi.y).0;
            if dots == 0 {
                return Err(err("the label length is 0 dots"));
            }
            dots
        }
        None => continuous_length(
            (src_page.width_px, src_page.height_px),
            src_page.dpi.unwrap_or(Dpi::square(203)),
            width,
            dpi,
            options.scaling,
        )?,
    };
    if u128::from(width) * u128::from(length) > MAX_PAGE_DOTS {
        return Err(err("the label is too large to print"));
    }
    let target = PageSetup {
        index: 0,
        width: Dots(width),
        length: Dots(length),
        dpi,
        options: options.clone(),
        last: true,
    };

    // Fit and dither the whole page, as the engine does.
    let stride = RasterBand::min_stride(width);
    let mut page = vec![0u8; stride * length as usize];
    let mut ditherer = reyin_formats::ditherer(map_dither(options.dither), width);
    let mut packed: Vec<u8> = Vec::new();
    let mut fitter = reyin_formats::Fitter::new(
        src_page,
        &target,
        map_scaling(options.scaling),
        options.orientation,
    );
    let mut sink = |band: reyin_model::raster::GrayBand<'_>| -> Result<(), reyin_model::Error> {
        packed.clear();
        let info = ditherer.band(&band, &mut packed);
        let start = info.y as usize * stride;
        let end = start + info.rows as usize * info.stride;
        let rows = info.rows as usize * info.stride;
        page.get_mut(start..end)
            .ok_or_else(|| reyin_model::Error::unsupported("band outside the page"))?
            .copy_from_slice(&packed[..rows]);
        Ok(())
    };
    fitter
        .process(&mut *source, &mut sink)
        .map_err(|e| e.to_string())?;

    let no_job: JobId = serde_json::from_str("\"00000000000000000000000000\"").map_err(err)?;
    let mut encoder = driver
        .new_job(
            profile,
            &JobSetup {
                job: no_job,
                options,
                copies: 1,
                pages: None,
                title: String::new(),
            },
        )
        .map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    encoder.begin_job(&mut out).map_err(|e| e.to_string())?;
    encoder
        .begin_page(&target, &mut out)
        .map_err(|e| e.to_string())?;
    let mut y = 0u32;
    while y < length {
        let rows = BAND_ROWS.min(length - y);
        let start = y as usize * stride;
        let end = start + rows as usize * stride;
        encoder
            .band(
                &RasterBand {
                    y,
                    rows,
                    width,
                    stride,
                    data: &page[start..end],
                },
                &mut out,
            )
            .map_err(|e| e.to_string())?;
        y += rows;
    }
    encoder
        .end_page(&target, &mut out)
        .map_err(|e| e.to_string())?;
    encoder.end_job(&mut out).map_err(|e| e.to_string())?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_label_document;
    use reyin_editor_core::{DataRecord, Editor};

    const REFERENCE_PROFILE: &str = "generic-tspl-203-usb-0416-5011";

    fn profile() -> &'static DeviceProfile {
        Catalog::builtin()
            .device(REFERENCE_PROFILE)
            .expect("profile")
    }

    fn label_png(width_um: i32, length_um: i32) -> Vec<u8> {
        let resolved = Editor::new(test_label_document(width_um, length_um))
            .resolve(&DataRecord::new())
            .expect("resolve");
        crate::preview_png(&resolved).expect("render")
    }

    #[test]
    fn the_reference_printer_is_found_by_its_usb_ids() {
        assert!(usb_filters().contains(&(0x0416, 0x5011)));
        let found = profile_for_usb(0x0416, 0x5011, Some("POS Label Printer"), Some("Printer"));
        assert_eq!(found.map(|p| p.id.as_str()), Some(REFERENCE_PROFILE));
        // The same ids with another product string are only a candidate: ask, do not guess.
        assert!(profile_for_usb(0x0416, 0x5011, Some("Receipt"), None).is_none());
        assert!(profile_for_usb(0x1234, 0x5678, None, None).is_none());
    }

    #[test]
    fn a_usb_choice_names_its_profile() {
        let choice = usb_choice(profile());
        assert_eq!(choice, "usb|generic-tspl-203-usb-0416-5011");
        assert_eq!(
            profile_of_choice(&choice).map(|p| p.id.as_str()),
            Some(REFERENCE_PROFILE)
        );
        assert_eq!(profile_dpi(profile()), Some(203));
        // A server address, the simulator, an empty choice and an unknown profile are not USB.
        for other in ["", "sim", "http://127.0.0.1:8632", "usb|nope", "usb|"] {
            assert!(profile_of_choice(other).is_none(), "{other}");
        }
    }

    /// A network printer choice carries its profile and its address, and nothing else is one.
    #[test]
    fn a_network_choice_names_its_profile_and_its_address() {
        let choice = tcp_choice(profile(), "192.168.1.50:9100");
        assert_eq!(
            choice,
            "tcp|generic-tspl-203-usb-0416-5011|192.168.1.50:9100"
        );
        assert_eq!(
            profile_of_choice(&choice).map(|p| p.id.as_str()),
            Some(REFERENCE_PROFILE)
        );
        assert_eq!(tcp_address_of_choice(&choice), Some("192.168.1.50:9100"));
        let v6 = tcp_choice(profile(), "[fd00::1]:9101");
        assert_eq!(tcp_address_of_choice(&v6), Some("[fd00::1]:9101"));
        // Without an address, without a profile, or with a profile that is gone, it names no
        // printer.
        for broken in [
            "tcp|generic-tspl-203-usb-0416-5011",
            "tcp|generic-tspl-203-usb-0416-5011|",
            "tcp|nope|192.168.1.50:9100",
            "tcp||192.168.1.50:9100",
            "tcp|",
        ] {
            assert!(profile_of_choice(broken).is_none(), "{broken}");
        }
        // The other kinds of choice carry no network address.
        for other in [
            "tcp|generic-tspl-203-usb-0416-5011",
            "tcp|generic-tspl-203-usb-0416-5011|",
            "tcp|",
            "ble|generic-tspl-203-usb-0416-5011|A1B2",
            "usb|generic-tspl-203-usb-0416-5011",
            "http://192.168.1.50:9100",
            "",
        ] {
            assert_eq!(tcp_address_of_choice(other), None, "{other}");
        }
        assert_eq!(ble_id_of_choice(&choice), None);
    }

    #[test]
    fn only_drivers_that_run_in_the_browser_are_offered() {
        let catalog = Catalog::builtin();
        let zpl = catalog
            .devices()
            .find(|p| p.driver == "zpl")
            .expect("a zpl profile");
        let err = encode_label(
            zpl,
            &label_png(40_000, 30_000),
            40_000,
            30_000,
            Adjust::default(),
        )
        .expect_err("zpl is not wired in");
        assert!(err.contains("zpl"), "{err}");
        let filters = usb_filters();
        for p in catalog.devices().filter(|p| p.driver != "tspl") {
            for m in &p.match_rules.usb {
                // Another driver's ids are listed only if a TSPL profile shares them.
                if filters.contains(&(m.vid, m.pid)) {
                    assert!(catalog.devices().any(|t| {
                        t.driver == "tspl"
                            && t.match_rules
                                .usb
                                .iter()
                                .any(|u| (u.vid, u.pid) == (m.vid, m.pid))
                    }));
                }
            }
        }
    }

    #[test]
    fn a_label_becomes_a_tspl_job() {
        let bytes = encode_label(
            profile(),
            &label_png(40_000, 30_000),
            40_000,
            30_000,
            Adjust::default(),
        )
        .expect("encodes");
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("SIZE 40"), "{text}");
        assert!(text.contains("BITMAP"), "{text}");
        assert!(text.contains("PRINT 1"), "{text}");
        // A different label gives different bytes; a repeat gives the same.
        let again = encode_label(
            profile(),
            &label_png(40_000, 30_000),
            40_000,
            30_000,
            Adjust::default(),
        )
        .expect("encodes");
        assert_eq!(bytes, again);
        let other = encode_label(
            profile(),
            &label_png(50_000, 30_000),
            50_000,
            30_000,
            Adjust::default(),
        )
        .expect("encodes");
        assert_ne!(bytes, other);
    }

    #[test]
    fn a_bad_image_is_an_error_not_a_panic() {
        let e = encode_label(profile(), b"not a png", 40_000, 30_000, Adjust::default());
        assert!(e.is_err());
        let e = encode_label(
            profile(),
            &label_png(40_000, 30_000),
            0,
            30_000,
            Adjust::default(),
        );
        assert!(e.is_err());
    }

    #[test]
    fn the_continuous_length_follows_the_content() {
        let d = Dpi::square(203);
        assert_eq!(
            continuous_length((400, 200), d, 800, d, Scaling::Fit),
            Ok(400)
        );
        assert_eq!(
            continuous_length((400, 200), d, 800, d, Scaling::None),
            Ok(200)
        );
        assert_eq!(
            continuous_length((400, 200), d, 800, d, Scaling::Auto),
            Ok(200)
        );
        assert_eq!(
            continuous_length((400, 200), d, 200, d, Scaling::Auto),
            Ok(100)
        );
        assert!(continuous_length((0, 200), d, 800, d, Scaling::Fit).is_err());
    }

    #[test]
    fn the_adjustments_change_the_job() {
        let png = label_png(40_000, 30_000);
        let plain =
            encode_label(profile(), &png, 40_000, 30_000, Adjust::default()).expect("plain");
        let moved = Adjust {
            extra_feed_um: 3_000,
            shift_right_um: 2_000,
            shift_down_um: 1_000,
        };
        let adjusted = encode_label(profile(), &png, 40_000, 30_000, moved).expect("adjusted");
        assert_ne!(plain, adjusted);
    }

    /// Bytes the desktop pipeline (`reyin-core` through `real_print`) writes to a
    /// simulated reference printer, for the same label.
    #[cfg(feature = "desktop")]
    mod desktop_parity {
        use super::*;
        use std::sync::{Arc, Mutex};

        use reyin::sim::{Emulator, SimDevice, SimProvider};
        use reyin_model::device::TransportTuning;
        use reyin_model::transport::{
            DeviceAddress, DeviceEvent, DiscoveredDevice, LinkState, PortStatus, Transport,
            TransportError, TransportInfo, TransportKind, TransportProvider,
        };

        struct Recording {
            inner: Box<dyn Transport>,
            log: Arc<Mutex<Vec<u8>>>,
        }

        #[async_trait::async_trait]
        impl Transport for Recording {
            fn info(&self) -> &TransportInfo {
                self.inner.info()
            }
            async fn write_all(&self, buf: &[u8]) -> Result<(), TransportError> {
                self.log.lock().expect("log").extend_from_slice(buf);
                self.inner.write_all(buf).await
            }
            async fn read(
                &self,
                buf: &mut [u8],
                timeout: std::time::Duration,
            ) -> Result<usize, TransportError> {
                self.inner.read(buf, timeout).await
            }
            async fn soft_reset(&self) -> Result<(), TransportError> {
                self.inner.soft_reset().await
            }
            async fn port_status(&self) -> Result<Option<PortStatus>, TransportError> {
                self.inner.port_status().await
            }
            fn link_state(&self) -> tokio::sync::watch::Receiver<LinkState> {
                self.inner.link_state()
            }
            async fn close(&self) -> Result<(), TransportError> {
                self.inner.close().await
            }
        }

        struct Spy {
            inner: SimProvider,
            log: Arc<Mutex<Vec<u8>>>,
        }

        #[async_trait::async_trait]
        impl TransportProvider for Spy {
            fn kind(&self) -> TransportKind {
                self.inner.kind()
            }
            async fn discover(
                &self,
                timeout: std::time::Duration,
            ) -> Result<Vec<DiscoveredDevice>, TransportError> {
                self.inner.discover(timeout).await
            }
            fn watch(&self) -> futures_core::stream::BoxStream<'static, DeviceEvent> {
                self.inner.watch()
            }
            async fn open(
                &self,
                addr: &DeviceAddress,
                tuning: &TransportTuning,
            ) -> Result<Box<dyn Transport>, TransportError> {
                Ok(Box::new(Recording {
                    inner: self.inner.open(addr, tuning).await?,
                    log: Arc::clone(&self.log),
                }))
            }
        }

        /// Everything the desktop engine writes for this label, in order.
        fn desktop_bytes(png: &[u8], w: i32, l: i32, adjust: Adjust) -> Vec<u8> {
            let provider = SimProvider::new();
            let device = SimDevice::new(Emulator::Tspl, REFERENCE_PROFILE, "00000000000");
            // The simulator reports Zebra ids, so register it under the reference
            // profile directly instead of letting discovery pick a profile.
            let address = DeviceAddress {
                kind: TransportKind::Sim,
                address: device.address(),
            };
            provider.add(device);
            let log = Arc::new(Mutex::new(Vec::new()));
            let spy: Arc<dyn TransportProvider> = Arc::new(Spy {
                inner: provider,
                log: Arc::clone(&log),
            });
            // The simulator does not confirm a TSPL label, so do not wait a minute for it.
            let outcome = crate::real_print::print_known_within(
                vec![spy],
                "sim-tspl",
                Some((address, REFERENCE_PROFILE.to_string())),
                png,
                w,
                l,
                adjust,
                std::time::Duration::from_secs(2),
            )
            .expect("print");
            // The simulator does not confirm a TSPL label within the test's short wait;
            // what matters here is what was written before that.
            assert!(
                !matches!(outcome, crate::real_print::Outcome::Failed(_)),
                "{outcome:?}"
            );
            log.lock().expect("log").clone()
        }

        fn contains(haystack: &[u8], needle: &[u8]) -> bool {
            !needle.is_empty() && haystack.windows(needle.len()).any(|w| w == needle)
        }

        #[test]
        fn the_web_bytes_equal_what_the_desktop_sends() {
            for (w, l, adjust) in [
                (40_000, 30_000, Adjust::default()),
                (62_000, 29_000, Adjust::default()),
                (
                    40_000,
                    30_000,
                    Adjust {
                        extra_feed_um: 3_000,
                        shift_right_um: 2_000,
                        shift_down_um: -1_000,
                    },
                ),
                // Continuous stock: the length follows the image.
                (50_000, 0, Adjust::default()),
            ] {
                let png = label_png(w, if l == 0 { 25_000 } else { l });
                let web = encode_label(profile(), &png, w, l, adjust).expect("web encodes");
                let desktop = desktop_bytes(&png, w, l, adjust);
                // Exactly one copy of the job, and nothing else but a few status queries.
                assert_eq!(desktop.windows(web.len()).filter(|w| *w == web).count(), 1);
                assert!(
                    desktop.len() - web.len() < 64,
                    "{w}x{l}: {} extra bytes besides the job",
                    desktop.len() - web.len()
                );
                assert!(
                    contains(&desktop, &web),
                    "{w}x{l} {adjust:?}: the web job ({} bytes) is not what the desktop wrote ({} bytes)",
                    web.len(),
                    desktop.len()
                );
            }
        }

        /// The TSPL lines of one job and the `BITMAP` rows it carries, in order.
        fn tspl_lines(bytes: &[u8]) -> (Vec<String>, u32) {
            let (mut lines, mut rows, mut at) = (Vec::new(), 0u32, 0usize);
            while at < bytes.len() {
                let rest = &bytes[at..];
                if rest.starts_with(b"BITMAP ") {
                    let head_end = rest
                        .iter()
                        .enumerate()
                        .filter(|(_, b)| **b == b',')
                        .nth(4)
                        .map(|(i, _)| i + 1)
                        .expect("BITMAP header");
                    let head = String::from_utf8_lossy(&rest[..head_end]).into_owned();
                    let fields: Vec<usize> = head["BITMAP ".len()..]
                        .split(',')
                        .take(4)
                        .map(|f| f.parse().expect("number"))
                        .collect();
                    rows += fields[3] as u32;
                    at += head_end + fields[2] * fields[3] + 2;
                    lines.push("BITMAP".into());
                } else {
                    let end = rest
                        .iter()
                        .position(|b| *b == b'\n')
                        .map_or(rest.len(), |i| i + 1);
                    lines.push(String::from_utf8_lossy(&rest[..end]).trim().to_string());
                    at += end;
                }
            }
            (lines, rows)
        }

        /// Three copies of a 100 x 150 mm label. The Print
        /// screen sends each copy as its own one-copy job through this path, so every
        /// copy must carry a whole page: setup, `CLS`, every row of the label, `PRINT 1,1`.
        #[test]
        fn every_copy_of_a_100_by_150_label_is_a_whole_page() {
            let png = label_png(100_000, 150_000);
            let first = desktop_bytes(&png, 100_000, 150_000, Adjust::default());
            for _ in 1..3 {
                let again = desktop_bytes(&png, 100_000, 150_000, Adjust::default());
                assert!(again == first, "a later copy differs from the first");
            }
            let (lines, rows) = tspl_lines(&first);
            // A status query (`ESC ! ?`, no line end) may precede the first line.
            let position = |name: &str| lines.iter().position(|l| l.contains(name));
            let cls = position("CLS").expect("CLS");
            let bitmap = position("BITMAP").expect("BITMAP");
            let print = lines.iter().rposition(|l| l == "PRINT 1,1").expect("PRINT");
            let last_bitmap = lines.iter().rposition(|l| l == "BITMAP").expect("BITMAP");
            assert!(position("SIZE 100.0 mm,150.0 mm").expect("SIZE") < cls);
            assert!(cls < bitmap && last_bitmap < print, "{lines:?}");
            assert_eq!(lines.iter().filter(|l| *l == "CLS").count(), 1);
            assert_eq!(lines.iter().filter(|l| l.starts_with("PRINT")).count(), 1);
            // 150 mm at 203 dpi is 1199 dots: every row of the label is sent.
            assert_eq!(rows, 1199, "{lines:?}");
        }
    }
}
