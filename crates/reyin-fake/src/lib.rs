//! The fake print path: submit a rendered label to a simulated printer.
//!
//! This is the shared test path (the "fake contract"): the editor and the
//! server exercise the same API the real backends use, but against a
//! simulated Zebra device, so a job completes with no hardware.
#![forbid(unsafe_code)]

use std::sync::Arc;
use std::time::Duration;

/// The simulated printers offered by the fake path.
pub const FAKE_PRINTERS: [&str; 3] = ["Zebra ZD421", "Zebra GK420d", "Zebra ZT411"];

/// The names of the simulated printers offered by the fake path.
pub fn list_fake_printers() -> Vec<String> {
    FAKE_PRINTERS.iter().map(|s| s.to_string()).collect()
}

/// What one print on a simulated printer produced: the job state, the pages the
/// printer printed and its timeline, for a harness that writes them to files.
#[derive(Clone, Debug)]
pub struct FakePrint {
    /// The job's id (a ULID, so ids sort by time): unique, usable in a file name.
    pub job: String,
    /// The job's final state.
    pub state: reyin::JobState,
    /// The pages the simulated printer printed, oldest first.
    pub pages: Vec<reyin::sim::SimPage>,
    /// What happened on the simulated printer, in order.
    pub timeline: Vec<reyin::sim::SimEvent>,
}

/// Print a rendered label (PNG bytes) to the named simulated printer and return
/// the resulting job state.
pub fn print_to_fake_device(png: &[u8], name: &str) -> Result<reyin::JobState, reyin::Error> {
    print_to_fake_device_captured(png, name).map(|print| print.state)
}

/// [`print_to_fake_device`], also returning the printed pages and the timeline.
pub fn print_to_fake_device_captured(png: &[u8], name: &str) -> Result<FakePrint, reyin::Error> {
    let data_dir = std::env::temp_dir().join(format!("reyin-fake-{}", reyin::JobId::new()));
    let device = reyin::sim::SimDevice::new(reyin::sim::Emulator::Zpl, "zebra-zd421-203", name);
    let provider = reyin::sim::SimProvider::new();
    provider.add(device.clone());

    let mut builder = reyin::Manager::builder()
        .data_dir(&data_dir)
        .transport(Arc::new(provider));
    for driver in reyin::Drivers::all() {
        builder = builder.driver(driver);
    }

    let manager = reyin::blocking::Manager::from_builder(builder)?;
    let discovered = manager.discover(Duration::from_millis(10))?;
    let printer_info = discovered.first().expect("simulated printer discovered");
    let printer = manager.printer(&printer_info.id)?;

    let info = printer.print(
        reyin::Document::Bytes {
            format: reyin::DocumentFormat::Png,
            data: png.to_vec().into(),
        },
        reyin::PrintOptions {
            media_size: Some(media_for(png)),
            ..Default::default()
        },
    )?;
    let state = info.state;
    let job = info.id.0.to_string();

    manager.shutdown()?;
    drop(printer);
    drop(manager);
    let _ = std::fs::remove_dir_all(data_dir);
    Ok(FakePrint {
        job,
        state,
        pages: device.printed(),
        timeline: device.timeline(),
    })
}

/// The resolution of the simulated printer (`zebra-zd421-203`).
const FAKE_DPI: i64 = 203;

/// The label size used when the bytes are not a PNG whose size can be read: 50 x 37 mm.
const FALLBACK_MEDIA_MM: (i32, i32) = (50, 37);

/// The width and height a PNG declares in its header, without decoding it.
fn png_size(png: &[u8]) -> Option<(u32, u32)> {
    const SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
    if png.len() < 24 || !png.starts_with(SIGNATURE) || &png[12..16] != b"IHDR" {
        return None;
    }
    let width = u32::from_be_bytes(png[16..20].try_into().ok()?);
    let height = u32::from_be_bytes(png[20..24].try_into().ok()?);
    (width > 0 && height > 0).then_some((width, height))
}

/// Micrometres for `dots` at the simulated printer's resolution, rounded up so the
/// printer's own conversion back to dots gives `dots` again.
fn dots_to_um(dots: u32) -> Option<reyin::Um> {
    let um = (i64::from(dots) * 25_400 + FAKE_DPI - 1) / FAKE_DPI;
    i32::try_from(um).ok().map(reyin::Um)
}

/// The label the picture is printed on: the picture's own size at 203 dpi (a rendered label
/// is drawn at the printer's resolution, so the printed page matches it dot for dot), or
/// 50 x 37 mm when the size cannot be read.
fn media_for(png: &[u8]) -> reyin::MediaSize {
    if let Some((width, height)) = png_size(png)
        && let (Some(width), Some(length)) = (dots_to_um(width), dots_to_um(height))
    {
        return reyin::MediaSize {
            width,
            length: Some(length),
        };
    }
    reyin::MediaSize {
        width: reyin::Um::from_mm(FALLBACK_MEDIA_MM.0),
        length: Some(reyin::Um::from_mm(FALLBACK_MEDIA_MM.1)),
    }
}

/// Print a rendered label (PNG bytes) to the default fake printer.
pub fn print_to_fake(png: &[u8]) -> Result<reyin::JobState, reyin::Error> {
    print_to_fake_device(png, FAKE_PRINTERS[0])
}

/// [`print_to_fake`], also returning the printed pages and the timeline.
pub fn print_to_fake_captured(png: &[u8]) -> Result<FakePrint, reyin::Error> {
    print_to_fake_device_captured(png, FAKE_PRINTERS[0])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_png_prints_end_to_end_on_the_fake() {
        let png = reyin_fixtures::input("gradient_400x300.png");
        let state = print_to_fake(&png).expect("print completes");
        assert_eq!(state, reyin::JobState::Completed);
    }

    #[test]
    fn a_captured_print_returns_one_page_and_its_timeline() {
        let png = reyin_fixtures::input("gradient_400x300.png");
        let print = print_to_fake_captured(&png).expect("print completes");
        assert_eq!(print.state, reyin::JobState::Completed);
        assert_eq!(print.pages.len(), 1);
        // The page is the picture's own size, dot for dot.
        assert_eq!((print.pages[0].width, print.pages[0].length), (400, 300));
        assert_eq!(print.job.len(), 26, "a ULID: {}", print.job);
        assert!(print.job.bytes().all(|b| b.is_ascii_alphanumeric()));
        assert!(
            print
                .timeline
                .iter()
                .any(|event| matches!(event, reyin::sim::SimEvent::Printed(0)))
        );
    }

    #[test]
    fn the_media_follows_the_png_header_and_falls_back_otherwise() {
        let png = reyin_fixtures::input("gradient_400x300.png");
        assert_eq!(png_size(&png), Some((400, 300)));
        assert_eq!(png_size(b"abc"), None);
        assert_eq!(png_size(&png[..23]), None);
        for dots in [1, 280, 296, 300, 400, 812] {
            let um = dots_to_um(dots).expect("fits").0;
            // The ZPL driver's own conversion (round half up, `reyin-driver-zpl`).
            assert_eq!(
                (i64::from(um) * FAKE_DPI + 12_700) / 25_400,
                i64::from(dots),
                "{dots}"
            );
        }
        let fallback = media_for(b"not a png");
        assert_eq!(fallback.width, reyin::Um::from_mm(50));
        assert_eq!(fallback.length, Some(reyin::Um::from_mm(37)));
    }

    /// End to end: a 400 x 280 picture (which once printed 296 dots long) prints on a page of
    /// exactly its size.
    #[test]
    fn a_picture_prints_on_a_page_of_its_own_size() {
        let (width, length) = (400u32, 280u32);
        let stride = width.div_ceil(8) as usize;
        let mut raster = vec![0u8; stride * length as usize];
        raster[0] = 0x80;
        let png = reyin::sim::dump::page_png(&reyin::sim::SimPage {
            width,
            length,
            dpi: 203,
            raster: std::sync::Arc::new(raster),
            options_seen: std::sync::Arc::default(),
        })
        .expect("picture");
        let print = print_to_fake_captured(&png).expect("print");
        assert_eq!(print.state, reyin::JobState::Completed);
        assert_eq!(print.pages.len(), 1);
        assert_eq!(
            (print.pages[0].width, print.pages[0].length),
            (width, length)
        );
    }

    #[test]
    fn lists_three_fake_printers() {
        assert_eq!(
            list_fake_printers(),
            vec!["Zebra ZD421", "Zebra GK420d", "Zebra ZT411"]
        );
    }
}
