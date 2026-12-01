//! The reference generic TSPL printer must be recognised by its USB ids and product string.

use reyin_model::transport::DeviceIds;
use reyin_profiles::{Catalog, MatchedRule, WEAK_USB_SCORE};

/// What the reference printer reports (observed 2026-11-09 in the macOS USB registry; the serial is a placeholder).
fn reference_printer() -> DeviceIds {
    DeviceIds {
        usb_vid: Some(0x0416),
        usb_pid: Some(0x5011),
        usb_product: Some("POS Label Printer".into()),
        usb_manufacturer: Some("Printer".into()),
        usb_bcd_device: Some(0x0200),
        serial: Some("00000000000".into()),
        ..Default::default()
    }
}

#[test]
fn the_reference_usb_tspl_printer_is_recognised_at_full_score() {
    let catalog = Catalog::builtin();
    let matches = catalog.match_device(&reference_printer());
    let best = matches.first().expect("a match");
    assert_eq!(best.profile.id, "generic-tspl-203-usb-0416-5011");
    assert_eq!(best.profile.driver, "tspl");
    assert_eq!(best.score, 100);
}

#[test]
fn the_shared_id_without_a_label_product_string_is_only_a_candidate() {
    let catalog = Catalog::builtin();
    for product in [
        None,
        Some("POS Printer".to_string()),
        Some("USB Printing Support".to_string()),
    ] {
        let ids = DeviceIds {
            usb_product: product.clone(),
            ..reference_printer()
        };
        let matches = catalog.match_device(&ids);
        let best = matches.first().expect("a candidate");
        assert_eq!(
            best.profile.id, "generic-tspl-203-usb-0416-5011",
            "{product:?}"
        );
        assert_eq!(best.score, WEAK_USB_SCORE, "{product:?}");
        assert!(
            best.score < 60,
            "a weak match must not be chosen without confirmation"
        );
    }
}

#[test]
fn other_vendors_do_not_match() {
    let ids = DeviceIds {
        usb_vid: Some(0x1234),
        usb_pid: Some(0x5011),
        usb_product: Some("POS Label Printer".into()),
        ..Default::default()
    };
    assert!(Catalog::builtin().match_device(&ids).is_empty());
}

#[test]
fn the_shared_factory_bluetooth_name_only_suggests_an_explicit_choice() {
    let ids = DeviceIds {
        bt_name: Some("BlueTooth Printer".into()),
        ..Default::default()
    };
    let matches = Catalog::builtin().match_device(&ids);
    let best = matches.first().expect("a match");
    assert_eq!(best.profile.id, "generic-tspl-203-usb-0416-5011");
    assert_eq!(best.profile.driver, "tspl");
    assert_eq!(
        best.score, 20,
        "a shared factory name must remain below the pick threshold"
    );
    assert_eq!(best.rule, MatchedRule::BtNameHint);
    assert!(best.profile.match_rules.bt_name.is_empty());
    // The hint ignores case, and only the whole name counts.
    let upper = DeviceIds {
        bt_name: Some("BLUETOOTH PRINTER".into()),
        ..Default::default()
    };
    assert_eq!(
        Catalog::builtin().match_device(&upper)[0].profile.id,
        "generic-tspl-203-usb-0416-5011"
    );
    for other in ["BlueTooth Printer 2", "My BlueTooth Printer", "Printer"] {
        let ids = DeviceIds {
            bt_name: Some(other.into()),
            ..Default::default()
        };
        assert!(
            Catalog::builtin().match_device(&ids).is_empty(),
            "{other} must not match"
        );
    }
}

#[test]
fn the_reference_profile_allows_shifting_the_image() {
    // Without this range a non-zero left or top shift is refused for the whole job.
    let catalog = Catalog::builtin();
    let profile = catalog
        .device("generic-tspl-203-usb-0416-5011")
        .expect("reference profile");
    let range = profile.ranges.media_offset_um.expect("shift range");
    assert!(range.min < 0 && range.max > 0 && range.contains(0));
}
