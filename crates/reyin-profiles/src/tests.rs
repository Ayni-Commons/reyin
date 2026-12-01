use std::path::Path;

use reyin_model::capabilities::{Capabilities, IntRange};
use reyin_model::device::{
    DeviceProfile, Ieee1284Match, MatchRules, MediaLimits, Ranges, UsbMatch,
};
use reyin_model::document::Language;
use reyin_model::driver::{Driver, Identity, JobEncoder, ProbeQuery, StatusParse, StatusQuery};
use reyin_model::error::Error;
use reyin_model::geometry::Margins;
use reyin_model::ids::ProfileId;
use reyin_model::media::{MediaKind, MediaProfile, MediaSize};
use reyin_model::options::{PrintOptions, ResolvedOptions};
use reyin_model::raster::JobSetup;
use reyin_model::testing::NullDriver;
use reyin_model::transport::DeviceIds;
use reyin_model::units::{Dpi, Um};

use crate::{Catalog, MatchedRule, validate};

fn profile(id: &str) -> DeviceProfile {
    DeviceProfile {
        schema_version: 1,
        id: id.to_string(),
        vendor: "Test".to_string(),
        model: "Printer".to_string(),
        driver: "zpl".to_string(),
        driver_options: serde_json::json!({}),
        match_rules: MatchRules::default(),
        media: MediaLimits {
            resolutions: vec![Dpi::square(203)],
            resolution_query: false,
            max_width_dots: 832,
            min_length: Um(6_350),
            max_length: Um(990_000),
            print_area_offset_dots: 0,
        },
        features: reyin_model::capabilities::Features::empty(),
        label_modes: Vec::new(),
        print_methods: Vec::new(),
        rolls: Vec::new(),
        ranges: Ranges {
            darkness: reyin_model::device::DarknessRange {
                min: 0,
                max: 100,
                default: 50,
                native_min: 0,
                native_max: 30,
            },
            speed_ips_x10: IntRange {
                min: 20,
                max: 60,
                default: 40,
            },
            tear_offset_um: None,
            media_offset_um: None,
        },
        transport: reyin_model::device::TransportTuning::default(),
        quirks: reyin_model::device::Quirks::default(),
    }
}

fn media_profile(dpi: Dpi) -> MediaProfile {
    MediaProfile {
        schema_version: 1,
        id: ProfileId("test-media".to_string()),
        name: "Test media".to_string(),
        kind: MediaKind::DieCut,
        size: MediaSize {
            width: Um(101_600),
            length: Some(Um(152_400)),
        },
        gap_or_mark: Some(Um(3_000)),
        labels_across: 1,
        column_gap: Um(0),
        corner_radius: Um(0),
        margins: Margins::default(),
        dpi: reyin_model::media::DpiChoice::Fixed(dpi),
        options: PrintOptions::default(),
        pinned_printer: None,
        vendor_code: None,
    }
}

fn service() -> uuid::Uuid {
    match "6e400001-b5a3-f393-e0a9-e50e24dcca9e".parse() {
        Ok(service) => service,
        Err(error) => panic!("documented test UUID must parse: {error}"),
    }
}

fn ids() -> DeviceIds {
    DeviceIds {
        usb_vid: Some(0x0A5F),
        usb_pid: Some(0x0181),
        ieee1284: Some("MFG:Zebra Technologies;MDL:ZTC ZD421-203dpi;".to_string()),
        bt_name: Some("ZD421".to_string()),
        ble_services: vec![service()],
        serial: None,
        ..Default::default()
    }
}

#[test]
fn matching_scores_every_rule_and_combines_ble_with_name() {
    let mut usb = profile("usb");
    usb.match_rules.usb.push(UsbMatch::new(0x0A5F, 0x0181));
    let mut ieee = profile("ieee");
    ieee.match_rules.ieee1284.push(Ieee1284Match {
        mfg: "Zebra Technologies".to_string(),
        mdl: "^ZTC ZD421".to_string(),
    });
    let mut combined = profile("combined");
    combined.match_rules.bt_name.push("^ZD".to_string());
    combined.match_rules.ble_service.push(service());
    let mut name = profile("name");
    name.match_rules.bt_name.push("^ZD".to_string());
    let mut ble = profile("ble");
    ble.match_rules.ble_service.push(service());

    let catalog = Catalog::from_parts(vec![usb, ieee, combined, name, ble], Vec::new());
    let matches = catalog.match_device(&ids());
    let actual = matches
        .iter()
        .map(|matched| (matched.profile.id.as_str(), matched.score, matched.rule))
        .collect::<Vec<_>>();
    assert_eq!(
        actual,
        vec![
            ("usb", 100, MatchedRule::UsbVidPid),
            ("ieee", 90, MatchedRule::Ieee1284Model),
            ("combined", 80, MatchedRule::BleService),
            ("name", 60, MatchedRule::BtName),
            ("ble", 40, MatchedRule::BleService),
        ]
    );
}

#[test]
fn matching_returns_only_the_strongest_rule_per_profile() {
    let mut printer = profile("printer");
    printer.match_rules.usb.push(UsbMatch::new(0x0A5F, 0x0181));
    printer.match_rules.ieee1284.push(Ieee1284Match {
        mfg: "Zebra Technologies".to_string(),
        mdl: "ZD421".to_string(),
    });
    printer.match_rules.bt_name.push("ZD".to_string());
    printer.match_rules.ble_service.push(service());
    let catalog = Catalog::from_parts(vec![printer], Vec::new());
    let matches = catalog.match_device(&ids());
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].score, 100);
    assert_eq!(matches[0].rule, MatchedRule::UsbVidPid);
}

#[test]
fn ieee_ties_use_the_longer_literal_prefix() {
    let mut short = profile("a-short");
    short.match_rules.ieee1284.push(Ieee1284Match {
        mfg: "Zebra Technologies".to_string(),
        mdl: "^ZTC".to_string(),
    });
    let mut long = profile("z-long");
    long.match_rules.ieee1284.push(Ieee1284Match {
        mfg: "Zebra Technologies".to_string(),
        mdl: "^ZTC ZD421".to_string(),
    });
    let catalog = Catalog::from_parts(vec![short, long], Vec::new());
    let matches = catalog.match_device(&ids());
    assert_eq!(matches[0].profile.id, "z-long");
    assert_eq!(matches[0].score, 90);
}

#[test]
fn remaining_ties_use_ascending_profile_id() {
    let mut first = profile("a-printer");
    first.match_rules.bt_name.push("^ZD".to_string());
    let mut second = profile("z-printer");
    second.match_rules.bt_name.push("^ZD".to_string());
    let catalog = Catalog::from_parts(vec![second, first], Vec::new());
    let matches = catalog.match_device(&ids());
    assert_eq!(matches[0].profile.id, "a-printer");
    assert_eq!(matches[1].profile.id, "z-printer");
}

#[test]
fn ieee_requires_exact_manufacturer_and_matching_model() {
    let mut printer = profile("printer");
    printer.match_rules.ieee1284.push(Ieee1284Match {
        mfg: "Zebra Technologies".to_string(),
        mdl: "^ZTC ZD421-203dpi$".to_string(),
    });
    let catalog = Catalog::from_parts(vec![printer], Vec::new());
    assert_eq!(catalog.match_device(&ids()).len(), 1);

    let mut wrong_mfg = ids();
    wrong_mfg.ieee1284 = Some("MFG:zebra technologies;MDL:ZTC ZD421-203dpi".to_string());
    assert!(catalog.match_device(&wrong_mfg).is_empty());
}

#[test]
fn ieee_accepts_mixed_long_and_short_key_aliases() {
    let mut printer = profile("printer");
    printer.match_rules.ieee1284.push(Ieee1284Match {
        mfg: "Zebra Technologies".to_string(),
        mdl: "^ZTC ZD421-203dpi$".to_string(),
    });
    let catalog = Catalog::from_parts(vec![printer], Vec::new());

    for raw in [
        "MANUFACTURER:Zebra Technologies;MDL:ZTC ZD421-203dpi;",
        "MFG:Zebra Technologies;MODEL:ZTC ZD421-203dpi;",
        " manufacturer :Zebra Technologies; model :ZTC ZD421-203dpi;",
    ] {
        let mut device = ids();
        device.ieee1284 = Some(raw.to_string());
        let matches = catalog.match_device(&device);
        assert_eq!(matches.len(), 1, "failed to match {raw}");
        assert_eq!(matches[0].rule, MatchedRule::Ieee1284Model);
    }
}

#[test]
fn malformed_regex_does_not_match_or_panic() {
    let mut printer = profile("printer");
    printer.match_rules.bt_name.push("[".to_string());
    printer.match_rules.ieee1284.push(Ieee1284Match {
        mfg: "Zebra Technologies".to_string(),
        mdl: "(".to_string(),
    });
    let catalog = Catalog::from_parts(vec![printer], Vec::new());
    assert!(catalog.match_device(&ids()).is_empty());
}

#[test]
fn generic_lookup_is_optional_and_escpos_has_a_documented_default() {
    let catalog = Catalog::from_parts(
        vec![
            profile("generic-zpl-203"),
            profile("generic-escpos-80mm"),
            profile("generic-escpos-58mm"),
        ],
        Vec::new(),
    );
    assert_eq!(
        catalog
            .generic(Language::Zpl)
            .map(|profile| profile.id.as_str()),
        Some("generic-zpl-203")
    );
    assert_eq!(
        catalog
            .generic(Language::EscPos)
            .map(|profile| profile.id.as_str()),
        Some("generic-escpos-58mm")
    );
    assert!(catalog.generic(Language::BrotherRaster).is_none());
    assert!(
        catalog
            .generic(Language::Other("unknown".to_string()))
            .is_none()
    );
}

#[test]
fn structural_validation_reports_multiple_problems() {
    let mut printer = profile("Bad--id");
    printer.schema_version = 2;
    printer.vendor = " ".to_string();
    printer.driver_options = serde_json::Value::Null;
    printer.match_rules.bt_name.push("[".to_string());
    printer.media.resolutions.clear();
    printer.media.max_width_dots = 0;
    printer.media.max_length = Um(0);
    printer.ranges.darkness.min = -1;
    printer.ranges.darkness.max = 101;
    printer.ranges.darkness.default = 102;
    printer.ranges.darkness.native_min = 30;
    printer.ranges.darkness.native_max = 0;
    printer.ranges.speed_ips_x10.min = 60;
    printer.ranges.speed_ips_x10.max = 20;
    printer.transport.chunk_bytes = Some(0);

    let issues = crate::validate::validate_device_at(&printer, Path::new("bad.toml"));
    let messages = issues
        .iter()
        .map(|issue| issue.message.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    for expected in [
        "schema_version",
        "kebab-case",
        "vendor",
        "driver_options",
        "regex",
        "at least one resolution",
        "max_width_dots",
        "max_length_mm",
        "0..=100",
        "native_min",
        "speed_ips_x10.min",
        "speed_ips_x10.default",
        "chunk_bytes",
    ] {
        assert!(
            messages.contains(expected),
            "missing {expected:?} in {messages}"
        );
    }
}

#[test]
fn speed_ranges_reject_values_outside_u16_bounds() {
    for range in [
        IntRange {
            min: -1,
            max: 60,
            default: 40,
        },
        IntRange {
            min: 20,
            max: i32::from(u16::MAX) + 1,
            default: 40,
        },
    ] {
        let mut printer = profile("printer");
        printer.ranges.speed_ips_x10 = range;
        let issues = crate::validate::validate_device_at(&printer, Path::new("bad.toml"));
        assert_eq!(issues.len(), 1, "unexpected issues: {issues:?}");
        assert!(issues[0].message.contains("0..=65535"));
    }

    let mut boundary = profile("printer");
    boundary.ranges.speed_ips_x10 = IntRange {
        min: 0,
        max: i32::from(u16::MAX),
        default: i32::from(u16::MAX),
    };
    assert!(crate::validate::validate_device_at(&boundary, Path::new("valid.toml")).is_empty());
}

#[test]
fn fixed_media_dpi_rejects_zero_on_either_axis() {
    for dpi in [Dpi { x: 0, y: 203 }, Dpi { x: 203, y: 0 }] {
        let issues =
            crate::validate::validate_media_at(&media_profile(dpi), Path::new("bad-media.json"));
        assert_eq!(issues.len(), 1, "unexpected issues: {issues:?}");
        assert!(issues[0].message.contains("dpi fixed resolution"));
    }
}

#[test]
fn device_media_limits_reject_nonpositive_minimum_lengths() {
    for min_length in [Um(0), Um(-1)] {
        let mut printer = profile("printer");
        printer.media.min_length = min_length;
        let issues = crate::validate::validate_device_at(&printer, Path::new("bad.toml"));
        assert_eq!(issues.len(), 1, "unexpected issues: {issues:?}");
        assert_eq!(issues[0].message, "media.min_length_mm must be positive");
    }
}

#[test]
fn print_area_offset_must_leave_printable_width() {
    for offset in [832, 833] {
        let mut printer = profile("printer");
        printer.media.print_area_offset_dots = offset;
        let issues = crate::validate::validate_device_at(&printer, Path::new("bad.toml"));
        assert_eq!(issues.len(), 1, "unexpected issues: {issues:?}");
        assert_eq!(
            issues[0].message,
            "media.print_area_offset_dots must be less than media.max_width_dots"
        );
    }

    let mut boundary = profile("printer");
    boundary.media.print_area_offset_dots = 831;
    assert!(crate::validate::validate_device_at(&boundary, Path::new("valid.toml")).is_empty());
}

struct OptionsDriver(NullDriver);

impl Driver for OptionsDriver {
    fn id(&self) -> &'static str {
        "zpl"
    }

    fn language(&self) -> Language {
        Language::Zpl
    }

    fn capabilities(&self, profile: &DeviceProfile) -> Capabilities {
        self.0.capabilities(profile)
    }

    fn new_job(
        &self,
        profile: &DeviceProfile,
        setup: &JobSetup,
    ) -> Result<Box<dyn JobEncoder>, Error> {
        self.0.new_job(profile, setup)
    }

    fn settings_commands(
        &self,
        profile: &DeviceProfile,
        opts: &ResolvedOptions,
        out: &mut Vec<u8>,
    ) -> Result<(), Error> {
        self.0.settings_commands(profile, opts, out)
    }

    fn status_query(&self) -> Option<StatusQuery> {
        self.0.status_query()
    }

    fn parse_status(&self, reply: &[u8]) -> Result<StatusParse, Error> {
        self.0.parse_status(reply)
    }

    fn probe(&self) -> Option<ProbeQuery> {
        self.0.probe()
    }

    fn parse_probe(&self, reply: &[u8]) -> Option<Identity> {
        self.0.parse_probe(reply)
    }

    fn calibrate_commands(&self, out: &mut Vec<u8>) -> Option<()> {
        self.0.calibrate_commands(out)
    }

    fn identify_commands(&self, out: &mut Vec<u8>) -> Option<()> {
        self.0.identify_commands(out)
    }

    fn validate_options(&self, _options: &serde_json::Value) -> Vec<String> {
        vec!["compression is required".to_string()]
    }
}

#[test]
fn validation_delegates_driver_options_and_checks_driver_identity() {
    let printer = profile("printer");
    let issues = validate(&printer, &OptionsDriver(NullDriver));
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0].path, Path::new("printer"));
    assert!(issues[0].message.contains("compression is required"));

    let mismatch = validate(&printer, &NullDriver);
    assert!(
        mismatch
            .iter()
            .any(|issue| issue.message.contains("does not match"))
    );
}

#[test]
fn usb_rules_can_require_product_and_manufacturer_strings() {
    let mut label = profile("label");
    label.match_rules.usb.push(UsbMatch {
        product: Some("(?i)label".to_string()),
        manufacturer: Some("^Printer$".to_string()),
        ..UsbMatch::new(0x0416, 0x5011)
    });
    let catalog = Catalog::from_parts(vec![label], Vec::new());
    let mut ids = DeviceIds {
        usb_vid: Some(0x0416),
        usb_pid: Some(0x5011),
        usb_product: Some("POS Label Printer".to_string()),
        usb_manufacturer: Some("Printer".to_string()),
        ..Default::default()
    };
    assert_eq!(catalog.match_device(&ids).len(), 1);
    // A rule with a string pattern never matches a device that reports no string.
    ids.usb_manufacturer = None;
    assert!(catalog.match_device(&ids).is_empty());
    ids.usb_manufacturer = Some("Printer".to_string());
    ids.usb_product = Some("POS Printer".to_string());
    assert!(catalog.match_device(&ids).is_empty());
}

#[test]
fn weak_usb_rules_only_nominate_a_candidate() {
    let mut weak = profile("weak");
    weak.match_rules.usb.push(UsbMatch {
        weak: true,
        ..UsbMatch::new(0x0416, 0x5011)
    });
    let catalog = Catalog::from_parts(vec![weak], Vec::new());
    let ids = DeviceIds {
        usb_vid: Some(0x0416),
        usb_pid: Some(0x5011),
        ..Default::default()
    };
    let matches = catalog.match_device(&ids);
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].score, crate::WEAK_USB_SCORE);
    assert!(matches[0].score < 60);
}

#[test]
fn invalid_usb_string_patterns_are_validation_errors() {
    let mut bad = profile("bad");
    bad.match_rules.usb.push(UsbMatch {
        product: Some("(".to_string()),
        ..UsbMatch::new(0x0416, 0x5011)
    });
    let issues = validate(&bad, &NullDriver);
    assert!(
        issues
            .iter()
            .any(|i| i.message.contains("match.usb product regex is invalid")),
        "{issues:?}"
    );
}

#[test]
fn a_strong_rule_beats_a_weak_one_within_one_profile() {
    let mut p = profile("label");
    p.match_rules.usb.push(UsbMatch {
        product: Some("(?i)label".to_string()),
        ..UsbMatch::new(0x0416, 0x5011)
    });
    p.match_rules.usb.push(UsbMatch {
        weak: true,
        ..UsbMatch::new(0x0416, 0x5011)
    });
    let catalog = Catalog::from_parts(vec![p], Vec::new());
    let mut ids = DeviceIds {
        usb_vid: Some(0x0416),
        usb_pid: Some(0x5011),
        usb_product: Some("POS Label Printer".to_string()),
        ..Default::default()
    };
    assert_eq!(catalog.match_device(&ids)[0].score, 100);
    ids.usb_product = Some("POS Printer".to_string());
    assert_eq!(catalog.match_device(&ids)[0].score, crate::WEAK_USB_SCORE);
}

#[test]
fn usb_rules_need_the_same_vendor_and_product_id() {
    let mut p = profile("label");
    p.match_rules.usb.push(UsbMatch {
        product: Some("(?i)label".to_string()),
        ..UsbMatch::new(0x0416, 0x5011)
    });
    let catalog = Catalog::from_parts(vec![p], Vec::new());
    let ids = DeviceIds {
        usb_vid: Some(0x0416),
        usb_pid: Some(0x5012),
        usb_product: Some("POS Label Printer".to_string()),
        ..Default::default()
    };
    assert!(catalog.match_device(&ids).is_empty());
}

#[test]
fn a_manufacturer_only_rule_matches_on_the_manufacturer_string() {
    let mut p = profile("maker");
    p.match_rules.usb.push(UsbMatch {
        manufacturer: Some("^Acme".to_string()),
        ..UsbMatch::new(0x1234, 0x0001)
    });
    let catalog = Catalog::from_parts(vec![p], Vec::new());
    let mut ids = DeviceIds {
        usb_vid: Some(0x1234),
        usb_pid: Some(0x0001),
        usb_manufacturer: Some("Acme Corp".to_string()),
        ..Default::default()
    };
    assert_eq!(catalog.match_device(&ids).len(), 1);
    ids.usb_manufacturer = Some("Other".to_string());
    assert!(catalog.match_device(&ids).is_empty());
}

#[test]
fn name_hints_are_low_ranked_stable_and_do_not_strengthen_services() {
    let mut a = profile("a-hint");
    a.match_rules.bt_name_hint.push("^ZD".into());
    let mut z = a.clone();
    z.id = "z-hint".into();
    let mut ble = a.clone();
    ble.id = "service".into();
    ble.match_rules.ble_service.push(service());
    let mut strong = a.clone();
    strong.id = "strong".into();
    strong.match_rules.usb.push(UsbMatch::new(0x0A5F, 0x0181));
    let catalog = Catalog::from_parts(vec![z, strong, ble, a], Vec::new());
    let actual = catalog
        .match_device(&ids())
        .into_iter()
        .map(|m| (m.profile.id.as_str(), m.score, m.rule))
        .collect::<Vec<_>>();
    assert_eq!(
        actual,
        vec![
            ("strong", 100, MatchedRule::UsbVidPid),
            ("service", 40, MatchedRule::BleService),
            ("a-hint", 20, MatchedRule::BtNameHint),
            ("z-hint", 20, MatchedRule::BtNameHint),
        ]
    );
}

#[test]
fn invalid_name_hints_are_rejected_and_never_match() {
    let mut p = profile("bad-hint");
    p.match_rules.bt_name_hint.push("[".into());
    let issues = crate::validate::validate_device_at(&p, Path::new("bad.toml"));
    assert!(
        issues
            .iter()
            .any(|i| i.message.contains("match.bt_name_hint regex is invalid"))
    );
    assert!(
        Catalog::from_parts(vec![p], Vec::new())
            .match_device(&ids())
            .is_empty()
    );
}

#[test]
fn bundled_factory_name_is_an_exact_case_insensitive_hint_with_pacing() {
    let catalog = Catalog::builtin();
    for name in [
        "BlueTooth Printer",
        "bluetooth printer",
        "BLUETOOTH PRINTER",
    ] {
        let matches = catalog.match_device(&DeviceIds {
            bt_name: Some(name.into()),
            ..Default::default()
        });
        assert_eq!(matches.len(), 1);
        let m = matches[0];
        assert_eq!(m.profile.id, "generic-tspl-203-usb-0416-5011");
        assert_eq!((m.score, m.rule), (20, MatchedRule::BtNameHint));
        assert!(m.profile.match_rules.bt_name.is_empty());
        assert_eq!(
            m.profile.transport.ble.as_ref().map(|b| b.chunk_delay_ms),
            Some(20)
        );
        assert_eq!(m.profile.driver_options["bitmap_polarity"], "zero-is-black");
    }
    for name in [
        "BlueTooth Printer 2",
        "My BlueTooth Printer",
        "BlueToothPrinter",
    ] {
        assert!(
            catalog
                .match_device(&DeviceIds {
                    bt_name: Some(name.into()),
                    ..Default::default()
                })
                .is_empty()
        );
    }
}

#[test]
fn identification_leads_are_valid_and_stay_below_auto_selection() {
    let leads = crate::identification_leads();
    assert!(!leads.is_empty());
    let catalog = Catalog::builtin();
    for lead in leads {
        assert!(
            lead.confidence.suggestion_score() < 60,
            "lead {} must stay a suggestion, never an automatic match",
            lead.id
        );
        if !lead.profile_hint.is_empty() {
            assert!(
                catalog.device(&lead.profile_hint).is_some(),
                "lead {} references missing profile {}",
                lead.id,
                lead.profile_hint
            );
        }
    }
}
