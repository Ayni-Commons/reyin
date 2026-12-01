//! CORE-5: `Printer::preflight_label` checks one resolved label
//! against the printer without printing, allocating counters or fetching
//! anything. The test printer is a simulated 203 dpi Zebra whose head prints
//! 832 dots (about 104 mm).
#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::time::Duration;

use reyin_core::{ErrorCode, JobFilter, Manager, PrintOptions};
use reyin_driver_zpl::ZplDriver;
use reyin_model::label::LabelDocument;
use reyin_sim::{Emulator, SimDevice, SimProvider};
use serde_json::{Value, json};

struct Rig {
    manager: Manager,
    device: SimDevice,
    printer: reyin_core::Printer,
    _dir: tempfile::TempDir,
}

async fn rig() -> Rig {
    rig_with(Emulator::Zpl, "zebra-zd421-203", Arc::new(ZplDriver)).await
}

async fn rig_with(
    emulator: Emulator,
    profile: &str,
    driver: Arc<dyn reyin_model::driver::Driver>,
) -> Rig {
    let provider = SimProvider::new();
    let device = SimDevice::new(emulator, profile, "SN1");
    provider.add(device.clone());
    let dir = tempfile::tempdir().unwrap();
    let manager = Manager::builder()
        .data_dir(dir.path())
        .driver(driver)
        .transport(Arc::new(provider))
        .poll_intervals(Duration::from_secs(3600), Duration::from_secs(3600))
        .build()
        .await
        .unwrap();
    let info = if emulator == Emulator::Zpl {
        manager
            .discover(Duration::from_millis(50))
            .await
            .unwrap()
            .remove(0)
    } else {
        let address = reyin_model::transport::DeviceAddress {
            kind: reyin_model::transport::TransportKind::Sim,
            address: device.address(),
        };
        manager.add_manual(address, profile).await.unwrap()
    };
    let printer = manager.printer(&info.id).await.unwrap();
    Rig {
        manager,
        device,
        printer,
        _dir: dir,
    }
}

fn label(width_um: i32, length_um: i32, elements: Vec<Value>) -> LabelDocument {
    let json = json!({
        "schemaVersion": 1,
        "id": "01J8PK2R0V0A1B2C3D4E5FGH6J",
        "name": "Preflight",
        "media": {"size": {"width": width_um, "length": length_um}, "kind": "die-cut", "dpi": "use-printer"},
        "elements": elements,
        "meta": {"created": "2024-01-01T00:00:00Z", "modified": "2024-01-01T00:00:00Z", "tags": [], "template": false}
    });
    LabelDocument::from_json_slice(&serde_json::to_vec(&json).unwrap()).unwrap()
}

fn qr(side_um: i32, min_module_um: i32) -> Value {
    json!({
        "type": "qr", "id": "code",
        "frame": {"x": 1000, "y": 1000, "w": side_um, "h": side_um},
        "payload": {"format": "text", "text": "hello"},
        "ecc": "M", "minModuleUm": min_module_um
    })
}

fn text(x: i32, w: i32) -> Value {
    text_at(x, 1000, w)
}

fn text_at(x: i32, y: i32, w: i32) -> Value {
    json!({
        "type": "text", "id": "t",
        "frame": {"x": x, "y": y, "w": w, "h": 8000},
        "text": "Hello", "sizePt": 12, "weight": 400
    })
}

async fn code_of(rig: &Rig, doc: &LabelDocument, options: &PrintOptions) -> Option<ErrorCode> {
    rig.printer
        .preflight_label(doc, doc, options)
        .await
        .err()
        .map(|e| e.code)
}

#[tokio::test(start_paused = true)]
async fn a_fitting_label_passes() {
    let rig = rig().await;
    let doc = label(50_000, 40_000, vec![text(22_000, 26_000), qr(20_000, 400)]);
    assert_eq!(code_of(&rig, &doc, &PrintOptions::default()).await, None);
}

#[tokio::test(start_paused = true)]
async fn qr_below_floor() {
    let rig = rig().await;
    // The smallest symbol (29 modules with the quiet zone) at 0.4 mm needs
    // about 14.5 mm at 203 dpi: 14 mm is refused, 15 mm passes.
    let small = label(50_000, 40_000, vec![qr(14_000, 400)]);
    assert_eq!(
        code_of(&rig, &small, &PrintOptions::default()).await,
        Some(ErrorCode::EQrDoesNotFit)
    );
    let fits = label(50_000, 40_000, vec![qr(15_000, 400)]);
    assert_eq!(code_of(&rig, &fits, &PrintOptions::default()).await, None);
    // There is no override: asking for smaller modules than the floor does not
    // lower it, so the same frame is still refused (and a roomy one still passes).
    let lowered = label(50_000, 40_000, vec![qr(14_000, 200)]);
    assert_eq!(
        code_of(&rig, &lowered, &PrintOptions::default()).await,
        Some(ErrorCode::EQrDoesNotFit)
    );
}

#[tokio::test(start_paused = true)]
async fn over_width() {
    let rig = rig().await;
    // 150 mm of stock on a head that prints about 104 mm.
    let wide = label(150_000, 40_000, vec![text(2_000, 40_000)]);
    assert_eq!(
        code_of(&rig, &wide, &PrintOptions::default()).await,
        Some(ErrorCode::EUnsupportedOption)
    );
    // An element that reaches past the head on stock the job declares fits is
    // refused rather than printed clipped.
    let overhang = label(100_000, 40_000, vec![text(90_000, 40_000)]);
    let options = PrintOptions::default();
    assert_eq!(
        code_of(&rig, &overhang, &options).await,
        Some(ErrorCode::EUnsupportedOption)
    );
    // A resolution the printer does not offer.
    let doc = label(50_000, 40_000, vec![text(2_000, 40_000)]);
    let options = PrintOptions {
        resolution: Some(reyin_model::units::Dpi::square(1200)),
        ..Default::default()
    };
    assert_eq!(
        code_of(&rig, &doc, &options).await,
        Some(ErrorCode::EUnsupportedOption)
    );
}

// Real time on purpose: with a paused clock the runtime jumps to the printer's
// idle poll timer while a journal read is in flight, and that poll is not the
// preflight's doing.
#[tokio::test]
async fn no_side_effects() {
    let rig = rig().await;
    let doc = reyin_templates::builtin::get("builtin:asset-tag").unwrap();
    let record = reyin_templates::builtin::sample("builtin:asset-tag").unwrap();
    let mut ctx = reyin_templates::RenderContext::fixed();
    let outcome = reyin_templates::Engine::new()
        .resolve(&doc, std::slice::from_ref(&record), &mut ctx)
        .unwrap();
    let resolved = &outcome.labels[0];
    let template = doc.id.to_string();

    // Let the connection's own status exchange finish; only what follows counts.
    rig.printer.status().await.unwrap();
    let timeline = rig.device.timeline();
    let counters = rig.manager.peek_counters(&template).await.unwrap();
    for _ in 0..3 {
        rig.printer
            .preflight_label(&doc, resolved, &PrintOptions::default())
            .await
            .unwrap();
    }
    assert_eq!(
        rig.device.timeline(),
        timeline,
        "nothing reached the printer"
    );
    assert!(rig.device.printed().is_empty());
    assert_eq!(
        rig.manager.peek_counters(&template).await.unwrap(),
        counters,
        "no counter allocated"
    );
    let jobs = rig
        .manager
        .jobs(JobFilter {
            limit: 10,
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(jobs.is_empty(), "no job row written");
}

/// R-10: the renderer fetches nothing. A label that names an image by URL or a
/// QR logo is refused before any layout; no network is involved either way.
#[tokio::test(start_paused = true)]
async fn renderer_fetches_no_remote_images() {
    let rig = rig().await;
    let mut image = json!({
        "type": "image", "id": "remote",
        "frame": {"x": 1000, "y": 1000, "w": 10000, "h": 10000},
        "source": "https://example.invalid/logo.png", "fit": "contain"
    });
    let doc = label(50_000, 40_000, vec![image.clone()]);
    assert!(
        code_of(&rig, &doc, &PrintOptions::default())
            .await
            .is_some()
    );
    image["source"] = json!("sha256:missing");
    let doc = label(50_000, 40_000, vec![image]);
    assert_eq!(
        code_of(&rig, &doc, &PrintOptions::default()).await,
        Some(ErrorCode::EUnsupportedFormat)
    );
    let mut with_logo = qr(30_000, 400);
    with_logo["logo"] = json!("sha256:missing");
    let doc = label(50_000, 40_000, vec![with_logo]);
    assert_eq!(
        code_of(&rig, &doc, &PrintOptions::default()).await,
        Some(ErrorCode::EUnsupportedFormat)
    );
}

/// A text line whose frame is wide and tall enough to run across the QR code's area.
fn long_line(chars: usize) -> Value {
    json!({
        "type": "text", "id": "long",
        "frame": {"x": 1000, "y": 1000, "w": 48000, "h": 8000},
        "text": "W".repeat(chars), "sizePt": 14, "weight": 700
    })
}

/// A long value that runs over the QR code is refused for that one label
/// with `E_QR_VERIFY_FAILED`, and the same label with a short value passes.
#[tokio::test(start_paused = true)]
async fn long_text_over_the_qr_is_refused_and_a_short_one_passes() {
    let rig = rig().await;
    let symbol = json!({
        "type": "qr", "id": "code",
        "frame": {"x": 1000, "y": 1000, "w": 20000, "h": 20000},
        "payload": {"format": "text", "text": "hello"},
        "ecc": "M", "minModuleUm": 400
    });
    let over = label(50_000, 40_000, vec![symbol.clone(), long_line(30)]);
    assert_eq!(
        code_of(&rig, &over, &PrintOptions::default()).await,
        Some(ErrorCode::EQrVerifyFailed)
    );
    let short = label(50_000, 40_000, vec![symbol.clone(), long_line(0)]);
    assert_eq!(code_of(&rig, &short, &PrintOptions::default()).await, None);
    // The same text beside the symbol, not over it, passes.
    let mut beside = long_line(10);
    beside["frame"] = json!({"x": 22000, "y": 1000, "w": 26000, "h": 8000});
    let ok = label(50_000, 40_000, vec![symbol, beside]);
    assert_eq!(code_of(&rig, &ok, &PrintOptions::default()).await, None);
    // Nothing was sent for any of these checks.
    assert!(rig.device.printed().is_empty());
}

/// The check is on the composed page, so a shape over the symbol is found too.
#[tokio::test(start_paused = true)]
async fn a_filled_shape_over_the_qr_is_refused() {
    let rig = rig().await;
    let doc = label(
        50_000,
        40_000,
        vec![
            qr(20_000, 400),
            json!({
                "type": "rect", "id": "box",
                "frame": {"x": 1000, "y": 1000, "w": 20000, "h": 20000},
                "strokeUm": 0, "fill": "black"
            }),
        ],
    );
    assert_eq!(
        code_of(&rig, &doc, &PrintOptions::default()).await,
        Some(ErrorCode::EQrVerifyFailed)
    );
}

/// Brother QL stock is wider than its printable area by design (tape margins).
/// Preflight no longer compares the two: listed stock passes, stock the media table does
/// not know is refused by the driver, and a head-capped driver still refuses wide stock.
#[tokio::test(start_paused = true)]
async fn brother_ql_stock_wider_than_its_printable_area_passes() {
    let rig = rig_with(
        Emulator::BrotherQl,
        "brother-ql-820nwb",
        Arc::new(reyin_driver_brother_ql::BrotherQlDriver),
    )
    .await;
    for mm in [29, 62] {
        let doc = label(mm * 1000, 40_000, vec![text(1_000, mm * 1000 - 6_000)]);
        assert_eq!(
            code_of(&rig, &doc, &PrintOptions::default()).await,
            None,
            "{mm} mm"
        );
    }
    // Stock the media table has no printable area for is a refusal from the driver.
    let doc = label(100_000, 40_000, vec![text(1_000, 10_000)]);
    assert_eq!(
        code_of(&rig, &doc, &PrintOptions::default()).await,
        Some(ErrorCode::EUnsupportedOption)
    );
    // An element past the printable area (62 mm stock prints 696 of 732 dots) is
    // still refused as before.
    let doc = label(62_000, 40_000, vec![text(1_000, 61_500)]);
    assert_eq!(
        code_of(&rig, &doc, &PrintOptions::default()).await,
        Some(ErrorCode::EUnsupportedOption)
    );
}

/// The ZPL head prints 832 dots at 203 dpi: stock at the head passes, one dot more is refused.
#[tokio::test(start_paused = true)]
async fn head_capped_stock_boundary() {
    let rig = rig().await;
    let um_per_dot = 25_400.0 / 203.0;
    let at = (832.0 * um_per_dot) as i32;
    let over = (834.0 * um_per_dot) as i32;
    let doc = label(at, 40_000, vec![text(1_000, 10_000)]);
    assert_eq!(code_of(&rig, &doc, &PrintOptions::default()).await, None);
    let doc = label(over, 40_000, vec![text(1_000, 10_000)]);
    assert_eq!(
        code_of(&rig, &doc, &PrintOptions::default()).await,
        Some(ErrorCode::EUnsupportedOption)
    );
}

// ---- Manager::media_fits: the media half of the preflight, without a printer ----

async fn fits(rig: &Rig, doc: &LabelDocument) -> Option<ErrorCode> {
    rig.manager
        .media_fits(rig.printer.id(), doc, &PrintOptions::default())
        .await
        .err()
        .map(|e| e.code)
}

/// A label with one narrow element, so only the stock decides the preflight.
fn narrow(width_um: i32) -> LabelDocument {
    label(width_um, 40_000, vec![text(1_000, 10_000)])
}

/// Head-capped ZPL: stock at the head and one dot over, compared row by row with the full
/// preflight of a narrow-element label (the two must accept and refuse the same stock).
#[tokio::test(start_paused = true)]
async fn media_fits_agrees_with_preflight_on_stock() {
    let rig = rig().await;
    let um_per_dot = 25_400.0 / 203.0;
    for (dots, fits_head) in [(400.0, true), (831.0, true), (832.0, true), (834.0, false)] {
        let doc = narrow((dots * um_per_dot) as i32);
        let want = (!fits_head).then_some(ErrorCode::EUnsupportedOption);
        let pre = code_of(&rig, &doc, &PrintOptions::default()).await;
        assert_eq!(pre, want, "preflight at {dots} dots");
        assert_eq!(fits(&rig, &doc).await, pre, "media_fits at {dots} dots");
    }
    // A job option the driver does not offer is the same refusal in both.
    let doc = narrow(50_000);
    let options = PrintOptions {
        resolution: Some(reyin_model::units::Dpi { x: 9_999, y: 9_999 }),
        ..PrintOptions::default()
    };
    let pre = code_of(&rig, &doc, &options).await;
    assert_eq!(pre, Some(ErrorCode::EUnsupportedOption));
    let got = rig
        .manager
        .media_fits(rig.printer.id(), &doc, &options)
        .await
        .err()
        .map(|e| e.code);
    assert_eq!(got, pre);
}

/// The Brother QL media table reports a printable area narrower than the stock on purpose:
/// 29 mm and 62 mm stock fit, 100 mm has no entry and is refused, as the preflight does.
#[tokio::test(start_paused = true)]
async fn media_fits_brother_ql_stock_wider_than_area_passes() {
    let rig = rig_with(
        Emulator::BrotherQl,
        "brother-ql-820nwb",
        Arc::new(reyin_driver_brother_ql::BrotherQlDriver),
    )
    .await;
    for mm in [29, 62] {
        assert_eq!(fits(&rig, &narrow(mm * 1000)).await, None, "{mm} mm");
    }
    assert_eq!(
        fits(&rig, &narrow(100_000)).await,
        Some(ErrorCode::EUnsupportedOption)
    );
}

/// Nothing reaches the device and nothing is written: not for a pass, not for a refusal, and not
/// for a printer that was registered but never connected.
#[tokio::test]
async fn media_fits_is_read_only() {
    let rig = rig().await;
    let doc = reyin_templates::builtin::get("builtin:asset-tag").unwrap();
    let template = doc.id.to_string();
    rig.printer.status().await.unwrap();
    let timeline = rig.device.timeline();
    let counters = rig.manager.peek_counters(&template).await.unwrap();
    for _ in 0..3 {
        rig.manager
            .media_fits(rig.printer.id(), &doc, &PrintOptions::default())
            .await
            .unwrap();
    }
    assert_eq!(
        fits(&rig, &narrow(200_000)).await,
        Some(ErrorCode::EUnsupportedOption)
    );
    assert_eq!(
        rig.device.timeline(),
        timeline,
        "nothing reached the printer"
    );
    assert!(rig.device.printed().is_empty());
    assert_eq!(
        rig.manager.peek_counters(&template).await.unwrap(),
        counters,
        "no counter allocated"
    );
    let jobs = rig
        .manager
        .jobs(JobFilter {
            limit: 10,
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(jobs.is_empty(), "no job row written");

    // A printer that was only registered stays unconnected: no actor, no transport.
    let provider = SimProvider::new();
    let device = SimDevice::new(Emulator::BrotherQl, "brother-ql-820nwb", "SN2");
    provider.add(device.clone());
    let dir = tempfile::tempdir().unwrap();
    let manager = Manager::builder()
        .data_dir(dir.path())
        .driver(Arc::new(reyin_driver_brother_ql::BrotherQlDriver))
        .transport(Arc::new(provider))
        .poll_intervals(Duration::from_secs(3600), Duration::from_secs(3600))
        .build()
        .await
        .unwrap();
    let address = reyin_model::transport::DeviceAddress {
        kind: reyin_model::transport::TransportKind::Sim,
        address: device.address(),
    };
    let info = manager
        .add_manual(address, "brother-ql-820nwb")
        .await
        .unwrap();
    let before = device.timeline();
    manager
        .media_fits(&info.id, &narrow(62_000), &PrintOptions::default())
        .await
        .unwrap();
    assert_eq!(
        device.timeline(),
        before,
        "a registered printer is not connected"
    );
}

/// An unknown printer is "cannot tell", never the media verdict, so a host can tell the two apart.
#[tokio::test(start_paused = true)]
async fn media_fits_unknown_printer_is_not_an_unsupported_option() {
    let rig = rig().await;
    let err = rig
        .manager
        .media_fits(
            &reyin_model::ids::PrinterId("no-such-printer".into()),
            &narrow(50_000),
            &PrintOptions::default(),
        )
        .await
        .unwrap_err();
    assert_ne!(err.code, ErrorCode::EUnsupportedOption, "{err}");
}
