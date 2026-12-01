//! Serialization round trips and the encode-and-send contract with the test doubles.

use reyin_model::label::*;
use reyin_model::media::DpiChoice;
use reyin_model::prelude::*;
use reyin_model::testing::{LoopbackTransport, NullDriver, test_profile};
use reyin_model::transport::{DeviceAddress, LinkState, TransportInfo};

fn rt<T: serde::Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug>(
    v: &T,
) -> String {
    let json = serde_json::to_string(v).expect("serialize");
    let back: T = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(&back, v);
    json
}

fn sample_label() -> LabelDocument {
    let t = time::macros::datetime!(2026-10-27 12:00 UTC);
    let frame = Rect {
        x: Um(1000),
        y: Um(1000),
        w: Um(50_000),
        h: Um(10_000),
    };
    let common = |id: &str| ElementCommon {
        id: id.into(),
        frame,
        rotation: Rotation::R0,
        locked: false,
        hidden: false,
        print_if: None,
    };
    LabelDocument {
        schema_version: 1,
        id: DocumentId::new(),
        name: "Shipping".into(),
        media: LabelMedia {
            size: MediaSize {
                width: Um::from_mm(100),
                length: Some(Um::from_mm(150)),
            },
            kind: MediaKind::DieCut,
            dpi: DpiChoice::UsePrinter,
        },
        orientation: Rotation::R90,
        margins: Margins {
            top: Um(1000),
            right: Um(1000),
            bottom: Um(1000),
            left: Um(1000),
        },
        variables: vec![
            VariableDecl {
                key: "name".into(),
                kind: VariableKind::Text { max_len: Some(40) },
                label: "Name".into(),
                required: true,
                default: None,
            },
            VariableDecl {
                key: "wifi_password".into(),
                kind: VariableKind::Secret { multiline: false },
                label: "Password".into(),
                required: true,
                default: None,
            },
            VariableDecl {
                key: "serial".into(),
                kind: VariableKind::Counter {
                    start: 1,
                    step: 1,
                    pad: 6,
                },
                label: "Serial".into(),
                required: false,
                default: None,
            },
        ],
        elements: vec![
            Element::Text(TextElement {
                common: common("t1"),
                text: "{{name}}".into(),
                font: None,
                size_pt: 12.0,
                weight: 700,
                italic: false,
                underline: false,
                strikethrough: false,
                align: HAlign::Center,
                valign: VAlign::Middle,
                line_spacing: 1.0,
                fit: TextFit::Shrink,
                invert: false,
                runs: Vec::new(),
            }),
            Element::Barcode(BarcodeElement {
                common: common("b1"),
                symbology: Symbology1d::Gs1_128,
                data: "(01)09506000134352".into(),
                module_um: Um(250),
                height_um: Um(15_000),
                human_readable: HumanReadable::Below,
                check_digit: false,
                gs1: true,
            }),
            Element::Qr(QrElement {
                common: common("q1"),
                payload: serde_json::json!({"format": "url", "url": "https://example.com"}),
                ecc: Ecc::Q,
                min_module_um: Um(500),
                version: None,
                logo: None,
            }),
            Element::Group(GroupElement {
                common: common("g1"),
                children: vec![
                    Element::Rect(RectElement {
                        common: common("r1"),
                        stroke_um: Um(300),
                        fill: Fill::None,
                        corner_radius_um: Um(0),
                    }),
                    Element::Counter(CounterElement {
                        common: common("c1"),
                        name: "serial".into(),
                        start: 1,
                        step: 1,
                        pad: 6,
                        prefix: "SN".into(),
                        suffix: String::new(),
                        style: TextStyle::default(),
                    }),
                ],
            }),
            Element::RawPassthrough(RawElement {
                common: common("raw1"),
                language: Language::Zpl,
                data: "^FO10,10^GB100,100,3^FS".into(),
            }),
        ],
        print_defaults: PrintOptions {
            darkness_pct: Some(60),
            ..Default::default()
        },
        length_mode: LengthMode::Auto {
            end_margin: Um(2000),
            min: Um::from_mm(20),
            max: Um::from_mm(300),
        },
        repeat: Some(RepeatSpec {
            across: 2,
            column_gap: Um(3000),
        }),
        meta: DocumentMeta {
            created: t,
            modified: t,
            tags: vec!["shipping".into()],
            template: true,
            paper: None,
            images: Default::default(),
        },
    }
}

#[test]
fn label_document_round_trips_with_file_format_names() {
    let doc = sample_label();
    let json = rt(&doc);
    // camelCase keys, kebab-case tags, rotation in degrees.
    for needle in [
        r#""schemaVersion":1"#,
        r#""type":"raw-passthrough""#,
        r#""symbology":"gs1-128""#,
        r#""orientation":90"#,
        r#""mode":"auto""#,
        r#""endMargin":2000"#,
        r#""type":"secret""#,
        r#""printIf":null"#,
        r#""created":"2026-10-27T12:00:00Z""#,
    ] {
        assert!(json.contains(needle), "missing {needle} in {json}");
    }
    assert!(doc.validate().is_empty(), "{:?}", doc.validate());
    assert!(doc.has_secrets());
}

#[test]
fn label_validation_finds_every_problem() {
    let mut doc = sample_label();
    doc.schema_version = 99;
    if let Element::Text(t) = &mut doc.elements[0] {
        t.common.id = "b1".into(); // duplicate of the barcode
    }
    doc.variables.push(VariableDecl {
        key: "Bad-Key".into(),
        kind: VariableKind::Boolean,
        label: "x".into(),
        required: false,
        default: None,
    });
    doc.variables.push(VariableDecl {
        key: "name".into(),
        kind: VariableKind::Boolean,
        label: "x".into(),
        required: false,
        default: None,
    });
    let issues = doc.validate();
    assert_eq!(issues.len(), 4, "{issues:?}");
}

#[test]
fn qr_min_module_floor_is_validated() {
    let mut doc = sample_label();
    {
        let Element::Qr(qr) = &mut doc.elements[2] else {
            panic!("sample QR element");
        };
        qr.min_module_um = Um(100);
    }
    let issues = doc.validate();
    assert!(
        issues
            .iter()
            .any(|issue| issue.contains("below the 400 µm floor")),
        "{issues:?}"
    );
    {
        let Element::Qr(qr) = &mut doc.elements[2] else {
            panic!("sample QR element");
        };
        qr.min_module_um = Um(QR_MIN_MODULE_UM);
    }
    assert!(doc.validate().is_empty(), "{:?}", doc.validate());
    // One micrometre below the floor is still rejected.
    {
        let Element::Qr(qr) = &mut doc.elements[2] else {
            panic!("sample QR element");
        };
        qr.min_module_um = Um(QR_MIN_MODULE_UM - 1);
    }
    assert!(
        doc.validate()
            .iter()
            .any(|issue| issue.contains("below the 400 µm floor"))
    );
}

#[test]
fn qr_floor_covers_nested_groups_and_migrates_on_load() {
    let json = serde_json::json!({
        "schemaVersion": 1,
        "id": "01J8PK2R0V0A1B2C3D4E5FGH6J",
        "name": "t",
        "media": {"size": {"width": 50000, "length": 30000}, "kind": "die-cut", "dpi": "use-printer"},
        "meta": {"created": "2026-01-01T00:00:00Z", "modified": "2026-01-01T00:00:00Z"},
        "elements": [{
            "type": "group", "id": "g", "frame": {"x": 0, "y": 0, "w": 20000, "h": 20000}, "children": [{
                "type": "qr", "id": "q",
                "frame": {"x": 0, "y": 0, "w": 20000, "h": 20000},
                "payload": {"format": "text", "text": "hi"},
                "minModuleUm": 100
            }]
        }]
    });
    // Direct serde (no load migration) still fails validation.
    let raw: LabelDocument = serde_json::from_value(json.clone()).expect("raw label parses");
    assert!(
        raw.validate()
            .iter()
            .any(|issue| issue.contains("below the 400 µm floor"))
    );
    // The load entry points migrate the value to the floor.
    let loaded = LabelDocument::from_json_slice(
        serde_json::to_string(&json)
            .expect("json serializes")
            .as_bytes(),
    )
    .expect("label loads");
    assert!(loaded.validate().is_empty(), "{:?}", loaded.validate());
    let Element::Group(group) = &loaded.elements[0] else {
        panic!("group");
    };
    let Element::Qr(qr) = &group.children[0] else {
        panic!("qr");
    };
    assert_eq!(qr.min_module_um, Um(QR_MIN_MODULE_UM));
}

#[test]
fn hostile_label_inputs_are_rejected_or_bounded() {
    // Unknown element type, bad rotation, wrong types: errors, never panics.
    for bad in [
        r#"{"type":"laser","id":"x"}"#,
        r#"{"type":"text","id":"x","frame":{"x":0,"y":0,"w":1,"h":1},"rotation":45,"text":"a"}"#,
        r#"{"type":"text","id":"x","frame":{"x":"0","y":0,"w":1,"h":1},"text":"a"}"#,
        r#"{"type":"text","id":"x","frame":{"x":3000000000,"y":0,"w":1,"h":1},"text":"a"}"#,
    ] {
        assert!(
            serde_json::from_str::<Element>(bad).is_err(),
            "accepted {bad}"
        );
    }
    // Deeply nested groups are reported, not recursed into without bound.
    let mut doc = sample_label();
    let frame = Rect::default();
    let mut el = Element::Line(LineElement {
        common: ElementCommon {
            id: "leaf".into(),
            frame,
            rotation: Rotation::R0,
            locked: false,
            hidden: false,
            print_if: None,
        },
        x2: Um(1),
        y2: Um(1),
        thickness_um: Um(100),
    });
    for i in 0..20 {
        el = Element::Group(GroupElement {
            common: ElementCommon {
                id: format!("g{i}"),
                frame,
                rotation: Rotation::R0,
                locked: false,
                hidden: false,
                print_if: None,
            },
            children: vec![el],
        });
    }
    doc.elements = vec![el];
    assert!(doc.validate().iter().any(|m| m.contains("nested")));
}

/// `label.json` with `n` nested groups around one line, as a JSON value (built without
/// recursion, so `n` can be huge).
fn nested_label_json(n: usize) -> serde_json::Value {
    let frame = serde_json::to_value(Rect::default()).expect("frame");
    let mut el = serde_json::json!({
        "type": "line", "id": "leaf", "frame": frame.clone(),
        "x2": 1, "y2": 1, "thicknessUm": 100
    });
    for i in 0..n {
        // Built by hand: `json!` would re-serialize `el` (recursively) on every level.
        let mut group = serde_json::Map::new();
        group.insert("type".into(), "group".into());
        group.insert("id".into(), format!("g{i}").into());
        group.insert("frame".into(), frame.clone());
        group.insert("children".into(), serde_json::Value::Array(vec![el]));
        el = serde_json::Value::Object(group);
    }
    let mut doc = serde_json::to_value(sample_label()).expect("doc");
    doc["elements"] = serde_json::Value::Array(vec![el]);
    doc
}

#[test]
fn deep_label_json_is_bounded_from_text_and_from_values() {
    // Up to the group limit: parses both ways and validates.
    let ok = nested_label_json(MAX_GROUP_DEPTH);
    let text = serde_json::to_vec(&ok).expect("text");
    let a = LabelDocument::from_json_slice(&text).expect("text parses");
    let b = LabelDocument::from_json_value(ok).expect("value parses");
    assert_eq!(a, b);
    assert!(a.validate().is_empty(), "{:?}", a.validate());
    // One group too many: still parses, and validation reports it.
    let nine =
        LabelDocument::from_json_value(nested_label_json(MAX_GROUP_DEPTH + 1)).expect("parses");
    assert!(nine.validate().iter().any(|m| m.contains("nested")));
    // Deeper than the JSON limit: rejected before deserializing, both ways.
    let deep = nested_label_json(20);
    let text = serde_json::to_vec(&deep).expect("text");
    assert!(matches!(
        LabelDocument::from_json_slice(&text),
        Err(LabelParseError::TooDeep)
    ));
    assert!(matches!(
        LabelDocument::from_json_value(deep),
        Err(LabelParseError::TooDeep)
    ));
    // Hostile depth: a value is rejected (and dropped) without recursion; text stops at
    // serde_json's own recursion limit.
    let started = std::time::Instant::now();
    assert!(matches!(
        LabelDocument::from_json_value(nested_label_json(100_000)),
        Err(LabelParseError::TooDeep)
    ));
    let text = format!(
        "{{\"elements\":{}{}}}",
        "[".repeat(100_000),
        "]".repeat(100_000)
    );
    assert!(matches!(
        LabelDocument::from_json_slice(text.as_bytes()),
        Err(LabelParseError::Invalid(_))
    ));
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
}

#[test]
fn secret_variables_cannot_carry_defaults() {
    let mut doc = sample_label();
    doc.variables = vec![VariableDecl {
        key: "pin".into(),
        kind: VariableKind::Secret { multiline: false },
        label: "PIN".into(),
        required: true,
        default: Some(serde_json::json!("1234")),
    }];
    assert!(doc.validate().iter().any(|m| m.contains("secret")));
    doc.variables[0].default = None;
    assert!(doc.validate().is_empty());
}

#[test]
fn media_profile_and_options_round_trip() {
    let m = MediaProfile {
        schema_version: 1,
        id: ProfileId("01JABCDEFGHJKMNPQRSTVWXYZ0".into()),
        name: "4x6".into(),
        kind: MediaKind::DieCut,
        size: MediaSize {
            width: Um::from_inches_f(4.0),
            length: Some(Um::from_inches_f(6.0)),
        },
        gap_or_mark: Some(Um(3000)),
        labels_across: 1,
        column_gap: Um(0),
        corner_radius: Um(1000),
        margins: Margins::default(),
        dpi: DpiChoice::Fixed(Dpi::square(203)),
        options: PrintOptions {
            label_mode: Some(LabelMode::PeelOff),
            dither: Some(reyin_model::options::Dither::Threshold { level: 100 }),
            ..Default::default()
        },
        pinned_printer: Some(PrinterId("usb:0a5f:0181:X".into())),
        vendor_code: None,
    };
    let json = rt(&m);
    assert!(
        json.contains(r#""labelMode":"peel-off""#) && json.contains(r#""threshold":{"level":100}"#),
        "{json}"
    );
    assert!(m.validate().is_empty());
    let bad = MediaProfile {
        labels_across: 0,
        kind: MediaKind::Continuous,
        ..m
    };
    assert_eq!(bad.validate().len(), 2);
}

#[test]
fn device_profile_round_trips_through_toml() {
    let p = test_profile();
    let toml_text = toml::to_string(&p).expect("toml");
    assert!(
        toml_text.contains("features = [\"gap_sensor\", \"status_query\"]"),
        "{toml_text}"
    );
    let back: DeviceProfile = toml::from_str(&toml_text).expect("parse");
    assert_eq!(back, p);
    // The example in the spec parses as written.
    // Windows checkouts may convert the Markdown to CRLF.
    let spec_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../docs/crates/reyin-profiles.md");
    // The specification is not in every checkout (source snapshots leave it out).
    let Ok(spec) = std::fs::read_to_string(spec_path) else {
        return;
    };
    let spec = spec.replace("\r\n", "\n");
    let doc = spec
        .split("```toml\n")
        .nth(1)
        .and_then(|rest| rest.split("```").next())
        .expect("spec has a toml example");
    let z: DeviceProfile = toml::from_str(doc).expect("documented profile parses");
    assert_eq!(z.match_rules.usb[0].pid, 0x0181);
    assert!(z.features.contains(Features::CUTTER));
    assert_eq!(
        z.transport.ble.as_ref().and_then(|b| b.mtu_target),
        Some(185)
    );
    assert_eq!(z.media.min_length, Um(6350));
    assert_eq!(z.media.max_length, Um(990_000));
    assert!(z.features.contains(Features::CONTINUOUS));
    // A misspelt key is an error, not silently ignored.
    let typo = doc.replace("needs_reset_before_job", "needs_reset_befor_job");
    assert!(toml::from_str::<DeviceProfile>(&typo).is_err());
    for bad in ["-1", "nan", "1e12"] {
        let t = doc.replace("min_length_mm = 6.35", &format!("min_length_mm = {bad}"));
        assert!(toml::from_str::<DeviceProfile>(&t).is_err(), "{bad}");
    }
}

#[test]
fn status_and_events_round_trip() {
    let mut s = PrinterStatus::idle();
    s.state = PrinterState::Stopped;
    s.reasons.insert(StateReason::MediaEmpty);
    s.reasons.insert(StateReason::Other("vendor-x".into()));
    rt(&s);
    let e = Event::JobPaused {
        job: JobId::new(),
        reason: PauseReason::Printer {
            reasons: vec![StateReason::CoverOpen],
        },
    };
    let json = rt(&e);
    assert!(json.contains(r#""type":"job-paused""#), "{json}");
}

#[tokio::test]
async fn downstream_crate_can_encode_and_send_without_hardware() {
    let profile = test_profile();
    let driver = NullDriver;
    let caps = driver.capabilities(&profile);
    let opts = PrintOptions {
        media_size: Some(MediaSize {
            width: Um::from_mm(50),
            length: Some(Um::from_mm(30)),
        }),
        ..Default::default()
    }
    .resolve(&caps)
    .expect("valid options");
    let setup = JobSetup {
        job: JobId::new(),
        options: opts.clone(),
        copies: 1,
        pages: Some(1),
        title: "test".into(),
    };
    let mut enc = driver.new_job(&profile, &setup).expect("job");
    let page = PageSetup {
        index: 0,
        width: Um::from_mm(50).to_dots(203),
        length: Um::from_mm(30).to_dots(203),
        dpi: Dpi::square(203),
        options: opts,
        last: true,
    };

    let mut out = Vec::new();
    enc.begin_job(&mut out).expect("begin");
    enc.begin_page(&page, &mut out).expect("page");
    let width = page.width.0;
    let stride = RasterBand::min_stride(width);
    let data = vec![0xAAu8; stride * 2];
    enc.band(
        &RasterBand {
            y: 0,
            rows: 2,
            width,
            stride,
            data: &data,
        },
        &mut out,
    )
    .expect("band");
    enc.end_page(&page, &mut out).expect("end page");
    enc.end_job(&mut out).expect("end");

    let t = LoopbackTransport::new(TransportInfo {
        address: DeviceAddress {
            kind: TransportKind::Sim,
            address: "sim:1".into(),
        },
        mtu: None,
        bidirectional: true,
    });
    t.write_all(&out).await.expect("write");
    let text = String::from_utf8(t.written()).expect("utf8");
    assert!(
        text.starts_with("JOB copies=1\nPAGE 0 400x240\nBAND 0 2 aaaa"),
        "{text}"
    );
    assert!(text.ends_with("ENDPAGE 0\nENDJOB\n"));

    // Status round trip through the transport.
    t.push_reply(b"EMPTY\n".to_vec());
    let mut buf = [0u8; 16];
    let n = t
        .read(&mut buf, std::time::Duration::from_millis(10))
        .await
        .expect("read");
    match driver.parse_status(&buf[..n]).expect("parse") {
        StatusParse::Complete(s) => assert!(s.reasons.contains(&StateReason::MediaEmpty)),
        StatusParse::NeedMore => panic!("expected a complete status"),
    }
    // A bad band is rejected by the encoder, and a lost link fails writes.
    assert!(
        enc.band(
            &RasterBand {
                y: 0,
                rows: 3,
                width,
                stride,
                data: &data
            },
            &mut Vec::new()
        )
        .is_err()
    );
    t.set_link_state(LinkState::Down);
    assert!(matches!(t.write_all(b"x").await, Err(TransportError::Gone)));
}

#[test]
fn secret_multiline_attribute_round_trips_and_defaults_to_false() {
    use reyin_model::label::VariableKind;
    let old: VariableKind = serde_json::from_str(r#"{"type":"secret"}"#).expect("serde");
    assert_eq!(old, VariableKind::Secret { multiline: false });
    // The default is not written, so existing documents keep their bytes.
    assert_eq!(
        serde_json::to_string(&old).expect("serde"),
        r#"{"type":"secret"}"#
    );
    let multi: VariableKind =
        serde_json::from_str(r#"{"type":"secret","multiline":true}"#).expect("serde");
    assert_eq!(multi, VariableKind::Secret { multiline: true });
    assert_eq!(
        serde_json::to_string(&multi).expect("serde"),
        r#"{"type":"secret","multiline":true}"#
    );
}

#[test]
fn binding_sample_with_a_multiline_secret_parses_and_round_trips() {
    use reyin_model::label::{LabelDocument, VariableKind};
    let text = include_str!("../../../bindings/dart/reyin_types/test/samples/label_document.json");
    let doc: LabelDocument = serde_json::from_str(text).expect("sample parses");
    let secrets: Vec<bool> = doc
        .variables
        .iter()
        .filter_map(|v| match v.kind {
            VariableKind::Secret { multiline } => Some(multiline),
            _ => None,
        })
        .collect();
    assert_eq!(secrets, [false, true]);
    let back = serde_json::to_value(&doc).expect("serializes");
    let kinds: Vec<&serde_json::Value> = back["variables"]
        .as_array()
        .expect("variables")
        .iter()
        .map(|v| &v["kind"])
        .filter(|k| k["type"] == "secret")
        .collect();
    assert_eq!(kinds[0], &serde_json::json!({"type": "secret"}));
    assert_eq!(
        kinds[1],
        &serde_json::json!({"type": "secret", "multiline": true})
    );
}

#[test]
fn embedded_png_references_are_bounded_and_content_addressed() {
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;
    use reyin_model::label::{MAX_EMBEDDED_IMAGE_BYTES, decode_embedded_images, image_asset_id};
    use std::collections::BTreeMap;

    let bytes = b"\x89PNG\r\n\x1a\n";
    let id = image_asset_id(bytes);
    let mut images = BTreeMap::from([(id.clone(), STANDARD.encode(bytes))]);
    assert_eq!(
        decode_embedded_images(&images).expect("valid content address")[&id],
        bytes
    );
    images.insert(id, STANDARD.encode(b"not a png"));
    assert!(decode_embedded_images(&images).is_err());
    let mut too_large = bytes.to_vec();
    too_large.resize(MAX_EMBEDDED_IMAGE_BYTES + 1, 0);
    let images = BTreeMap::from([(image_asset_id(&too_large), STANDARD.encode(too_large))]);
    assert!(decode_embedded_images(&images).is_err());
}

#[test]
fn embedded_pngs_preserve_the_wire_map_in_schema_two() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use reyin_model::label::{
        EMBEDDED_IMAGE_SCHEMA_VERSION, decode_embedded_images, image_asset_id,
    };
    let mut doc = sample_label();
    let json = serde_json::to_value(&doc).expect("encode v1");
    assert!(json["meta"].get("images").is_none());
    assert!(
        LabelDocument::from_json_value(json)
            .expect("read v1")
            .meta
            .images
            .is_empty()
    );

    let encoded = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAAAAAA6fptVAAAACklEQVR4nGNgAAAAAgABSK+kcQAAAABJRU5ErkJggg==";
    let bytes = STANDARD.decode(encoded).expect("test PNG");
    let id = image_asset_id(&bytes);
    std::sync::Arc::make_mut(&mut doc.meta.images).insert(id.clone(), encoded.into());
    assert!(doc.validate().iter().any(|p| p.contains("schemaVersion 2")));
    doc.schema_version = EMBEDDED_IMAGE_SCHEMA_VERSION;
    assert!(doc.validate().is_empty());
    let json = serde_json::to_value(&doc).expect("encode v2");
    let loaded = LabelDocument::from_json_value(json).expect("read v2");
    assert_eq!(loaded, doc);
    assert_eq!(
        decode_embedded_images(&loaded.meta.images).expect("decode PNG")[&id],
        bytes
    );
    std::sync::Arc::make_mut(&mut doc.meta.images).insert(image_asset_id(b"wrong"), encoded.into());
    assert!(doc.validate().iter().any(|p| p.contains("content address")));
}

#[test]
fn embedded_png_count_and_total_bytes_are_bounded() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use reyin_model::label::{
        MAX_EMBEDDED_IMAGE_BYTES, MAX_EMBEDDED_IMAGES, decode_embedded_images, image_asset_id,
    };
    let make = |count: usize, size: usize| {
        (0..count)
            .map(|n| {
                let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
                bytes.resize(size, n as u8);
                (image_asset_id(&bytes), STANDARD.encode(bytes))
            })
            .collect()
    };
    assert!(decode_embedded_images(&make(MAX_EMBEDDED_IMAGES + 1, 9)).is_err());
    assert!(decode_embedded_images(&make(4, MAX_EMBEDDED_IMAGE_BYTES)).is_ok());
    assert!(decode_embedded_images(&make(5, MAX_EMBEDDED_IMAGE_BYTES)).is_err());
}

#[test]
fn text_decorations_round_trip_only_with_revision_three() {
    let mut doc = sample_label();
    let Some(Element::Text(text)) = doc
        .elements
        .iter_mut()
        .find(|element| matches!(element, Element::Text(_)))
    else {
        panic!("sample has a text element");
    };
    text.underline = true;
    text.strikethrough = true;
    assert!(
        doc.validate()
            .iter()
            .any(|issue| issue.contains("schemaVersion 3"))
    );
    doc.schema_version = 3;
    assert!(doc.validate().is_empty());
    let json = serde_json::to_string(&doc).expect("serialize decorated label");
    let restored: LabelDocument = serde_json::from_str(&json).expect("read decorated label");
    assert_eq!(restored, doc);
}
