//! Regression tests for built-in catalog data and recorded device identifiers.

use std::fs;
use std::path::Path;

use reyin_model::driver::Driver;
use reyin_model::media::{MediaKind, MediaProfile, MediaSize};
use reyin_model::options::{MediaTracking, PrintOptions};
use reyin_model::testing::NullDriver;
use reyin_model::transport::DeviceIds;
use reyin_model::units::Um;
use reyin_profiles::{Catalog, MatchedRule};

fn load_ids(fixture: &str) -> DeviceIds {
    let path = Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/device-ids"
    ))
    .join(fixture);
    let json = fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("could not read {}: {error}", path.display()));
    serde_json::from_str(&json)
        .unwrap_or_else(|error| panic!("could not parse {}: {error}", path.display()))
}

fn media_named<'a>(catalog: &'a Catalog, name: &str) -> &'a MediaProfile {
    catalog
        .media()
        .find(|media| media.name == name)
        .unwrap_or_else(|| panic!("missing media profile {name:?}"))
}

#[test]
fn recorded_device_ids_match_the_intended_profiles() {
    let cases = [
        (
            "zebra-gk420d-203.json",
            "zebra-gk420d-203",
            100,
            MatchedRule::UsbVidPid,
        ),
        (
            "brother-ql-820nwb.json",
            "brother-ql-820nwb",
            100,
            MatchedRule::UsbVidPid,
        ),
        ("dymo-lw450.json", "dymo-lw450", 100, MatchedRule::UsbVidPid),
        (
            "tsc-te210-203.json",
            "tsc-te210-203",
            60,
            MatchedRule::BtName,
        ),
        (
            "zebra-zd421-203.json",
            "zebra-zd421-203",
            100,
            MatchedRule::UsbVidPid,
        ),
        ("niimbot-b1.json", "niimbot-b1", 40, MatchedRule::BleService),
        (
            "phomemo-m110.json",
            "phomemo-m110",
            40,
            MatchedRule::BleService,
        ),
    ];

    for (fixture, profile_id, score, rule) in cases {
        let matches = Catalog::builtin().match_device(&load_ids(fixture));
        let actual = matches
            .iter()
            .map(|matched| (matched.profile.id.as_str(), matched.score, matched.rule))
            .collect::<Vec<_>>();
        assert_eq!(actual, vec![(profile_id, score, rule)], "{fixture}");
    }
}

#[test]
fn required_media_stock_data_is_complete_and_unchanged() {
    let cases = [
        (
            "Shipping 4×6 in",
            MediaKind::DieCut,
            101_600,
            Some(152_400),
            None,
        ),
        (
            "Shipping 100×150 mm",
            MediaKind::DieCut,
            100_000,
            Some(150_000),
            None,
        ),
        (
            "Desktop 4×3 in",
            MediaKind::DieCut,
            101_600,
            Some(76_200),
            None,
        ),
        (
            "Desktop 3×2 in",
            MediaKind::DieCut,
            76_200,
            Some(50_800),
            None,
        ),
        (
            "Desktop 2.25×1.25 in",
            MediaKind::DieCut,
            57_150,
            Some(31_750),
            None,
        ),
        (
            "Desktop 2×1 in",
            MediaKind::DieCut,
            50_800,
            Some(25_400),
            None,
        ),
        (
            "Desktop 1.5×1 in",
            MediaKind::DieCut,
            38_100,
            Some(25_400),
            None,
        ),
        (
            "Continuous 62 mm",
            MediaKind::Continuous,
            62_000,
            None,
            None,
        ),
        (
            "Continuous 58 mm",
            MediaKind::Continuous,
            58_000,
            None,
            None,
        ),
        (
            "Die-cut 50×30 mm",
            MediaKind::DieCut,
            50_000,
            Some(30_000),
            None,
        ),
        (
            "Die-cut 40×30 mm",
            MediaKind::DieCut,
            40_000,
            Some(30_000),
            None,
        ),
        (
            "Die-cut 30×20 mm",
            MediaKind::DieCut,
            30_000,
            Some(20_000),
            None,
        ),
        (
            "Brother DK-11201 29×90 mm",
            MediaKind::DieCut,
            29_000,
            Some(90_000),
            Some("DK-11201"),
        ),
        (
            "Brother DK-11202 62×100 mm",
            MediaKind::DieCut,
            62_000,
            Some(100_000),
            Some("DK-11202"),
        ),
        (
            "Brother DK-22205 62 mm",
            MediaKind::Continuous,
            62_000,
            None,
            Some("DK-22205"),
        ),
        (
            "Brother DK-11204 17×54 mm",
            MediaKind::DieCut,
            17_000,
            Some(54_000),
            Some("DK-11204"),
        ),
        (
            "DYMO 30252 28×89 mm",
            MediaKind::DieCut,
            28_000,
            Some(89_000),
            Some("30252"),
        ),
        (
            "DYMO 30336 25×54 mm",
            MediaKind::DieCut,
            25_000,
            Some(54_000),
            Some("30336"),
        ),
        (
            "DYMO 99014 54×101 mm",
            MediaKind::DieCut,
            54_000,
            Some(101_000),
            Some("99014"),
        ),
        ("Receipt 58 mm", MediaKind::Receipt, 58_000, None, None),
        ("Receipt 80 mm", MediaKind::Receipt, 80_000, None, None),
    ];

    let catalog = Catalog::builtin();
    assert_eq!(catalog.media().count(), cases.len());
    for (name, kind, width, length, vendor_code) in cases {
        let media = media_named(catalog, name);
        assert_eq!(media.kind, kind, "{name}");
        assert_eq!(
            media.size,
            MediaSize {
                width: Um(width),
                length: length.map(Um),
            },
            "{name}"
        );
        assert_eq!(media.vendor_code.as_deref(), vendor_code, "{name}");
    }
}

#[test]
fn physical_stock_widths_resolve_for_their_intended_printers() {
    let cases = [
        ("generic-escpos-58mm", "Receipt 58 mm"),
        ("generic-escpos-80mm", "Receipt 80 mm"),
        ("brother-ql-820nwb", "Brother DK-22205 62 mm"),
    ];

    let catalog = Catalog::builtin();
    for (printer_id, media_name) in cases {
        let printer = catalog
            .device(printer_id)
            .unwrap_or_else(|| panic!("missing printer profile {printer_id:?}"));
        let media = media_named(catalog, media_name);
        let options = PrintOptions {
            media_size: Some(media.size),
            ..PrintOptions::default()
        };
        let resolved = options
            .resolve(&NullDriver.capabilities(printer))
            .unwrap_or_else(|violations| {
                panic!("{printer_id} rejected {media_name}: {violations:?}")
            });
        assert_eq!(resolved.media_size, media.size, "{media_name}");
        assert_eq!(resolved.media_tracking, MediaTracking::Continuous);
        assert_eq!(resolved.resolution, printer.media.resolutions[0]);
    }
}
