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
