//! The reference generic TSPL profile accepts the image shift and the tear offset.

#![allow(clippy::unwrap_used)]

use reyin_driver_tspl::TsplDriver;
use reyin_model::driver::Driver;
use reyin_model::media::MediaSize;
use reyin_model::options::PrintOptions;
use reyin_model::units::Um;
use reyin_profiles::Catalog;

fn options(left_mm: i32, top_mm: i32, tear_mm: i32) -> PrintOptions {
    PrintOptions {
        media_size: Some(MediaSize {
            width: Um::from_mm(100),
            length: Some(Um::from_mm(150)),
        }),
        media_left_offset: Some(Um::from_mm(left_mm)),
        media_top_offset: Some(Um::from_mm(top_mm)),
        tear_offset: Some(Um::from_mm(tear_mm)),
        ..Default::default()
    }
}

#[test]
fn shift_and_extra_feed_resolve_for_the_reference_printer() {
    let catalog = Catalog::builtin();
    let profile = catalog
        .device("generic-tspl-203-usb-0416-5011")
        .expect("reference profile");
    let caps = TsplDriver.capabilities(profile);
    assert!(
        caps.media_offset.is_some(),
        "the shift range reaches the capabilities"
    );
    let resolved = options(3, 2, 3)
        .resolve(&caps)
        .expect("small shifts resolve");
    assert_eq!(resolved.media_left_offset, Um::from_mm(3));
    assert_eq!(resolved.media_top_offset, Um::from_mm(2));
    // A shift beyond the printer's range is refused with a clear violation.
    assert!(options(40, 0, 0).resolve(&caps).is_err());
}

/// Three copies of one label on the reference printer, as the engine emits them
/// (one page per copy), with the given stock length (`None` = continuous roll).
fn three_copies(length_mm: Option<i32>) -> String {
    use reyin_model::raster::{JobSetup, PageSetup, RasterBand};
    let catalog = Catalog::builtin();
    let profile = catalog
        .device("generic-tspl-203-usb-0416-5011")
        .expect("reference profile");
    let options = PrintOptions {
        media_size: Some(MediaSize {
            width: Um::from_mm(100),
            length: length_mm.map(Um::from_mm),
        }),
        ..Default::default()
    }
    .resolve(&TsplDriver.capabilities(profile))
    .expect("options resolve");
    let mut encoder = TsplDriver
        .new_job(
            profile,
            &JobSetup {
                job: reyin_model::ids::JobId::new(),
                options: options.clone(),
                copies: 1,
                pages: Some(3),
                title: String::new(),
            },
        )
        .expect("job");
    let data = [0xF0u8; 100];
    let mut out = Vec::new();
    encoder.begin_job(&mut out).unwrap();
    for index in 0..3 {
        let page = PageSetup {
            index,
            width: reyin_model::units::Dots(800),
            length: reyin_model::units::Dots(1200),
            dpi: options.resolution,
            options: options.clone(),
            last: index == 2,
        };
        encoder.begin_page(&page, &mut out).unwrap();
        let band = RasterBand {
            y: 0,
            rows: 1,
            width: 800,
            stride: 100,
            data: &data,
        };
        encoder.band(&band, &mut out).unwrap();
        encoder.end_page(&page, &mut out).unwrap();
    }
    encoder.end_job(&mut out).unwrap();
    String::from_utf8_lossy(&out).into_owned()
}

/// Stock without a gap is printed as a continuous roll: every copy says `GAP 0 mm,0 mm`
/// and the printer never looks for a gap. As separate labels every copy asks for gap
/// tracking with the driver default. (A reported case of one label, two blank,
/// then a paper error was a sensor calibrated for a previous roll, not this encoding.)
#[test]
fn continuous_copies_never_ask_for_a_gap() {
    let continuous = three_copies(None);
    assert_eq!(
        continuous.matches("GAP 0 mm,0 mm\r\n").count(),
        3,
        "{continuous}"
    );
    assert_eq!(continuous.matches("GAP ").count(), 3, "{continuous}");
    assert_eq!(
        continuous.matches("PRINT 1,1\r\n").count(),
        3,
        "{continuous}"
    );

    let separate = three_copies(Some(150));
    assert_eq!(
        separate.matches("GAP 2.0 mm,0 mm\r\n").count(),
        3,
        "{separate}"
    );
    assert!(!separate.contains("GAP 0 mm"), "{separate}");
}
