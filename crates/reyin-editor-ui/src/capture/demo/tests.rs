#![allow(clippy::unwrap_used)]

use super::*;
use crate::capture::{Capture, parse_capture, set_for_test};
use dioxus::prelude::*;
use reyin_editor_core::{Command, DataRecord};
use serde_json::json;
use std::cell::RefCell;

thread_local! {
    static JOB: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
}

/// Run `job` inside a Dioxus runtime (the start-up code reads global signals), with remembered
/// label sizes off so no stored setting is read.
fn in_runtime(job: impl FnOnce() + 'static) {
    fn app() -> Element {
        use_hook(|| {
            *crate::REMEMBER_LABEL.write() = false;
            if let Some(job) = JOB.with(|slot| slot.borrow_mut().take()) {
                job();
            }
        });
        rsx! { span { "ok" } }
    }
    let _guard = crate::storage::TEST_SETTINGS_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    JOB.with(|slot| *slot.borrow_mut() = Some(Box::new(job)));
    let mut dom = VirtualDom::new(app);
    assert!(!dom.rebuild_to_vec().edits.is_empty());
}

const ALL: [DemoId; 3] = [DemoId::Shipping, DemoId::Price, DemoId::Qr];

fn asking(demo: Option<DemoId>) -> Capture {
    Capture { demo, theme: None }
}

fn ids_of(editor: &Editor) -> Vec<String> {
    editor
        .document()
        .elements
        .iter()
        .map(|e| e.common().id.clone())
        .collect()
}

fn variable(editor: &Editor, key: &str) -> serde_json::Value {
    editor
        .document()
        .variables
        .iter()
        .find(|v| v.key == key)
        .and_then(|v| v.default.clone())
        .unwrap_or_else(|| panic!("variable {key} has a default"))
}

fn text_of(editor: &Editor, id: &str) -> String {
    editor
        .resolve(&DataRecord::new())
        .unwrap()
        .text_of(id)
        .unwrap_or_else(|| panic!("text element {id}"))
        .to_string()
}

/// The 1-bit picture of the demo as the canvas draws it.
fn picture(editor: &Editor) -> Vec<u8> {
    let resolved = crate::resolve_at(editor, None).unwrap();
    crate::preview::render_preview(&resolved).unwrap().png
}

fn pixels_of(png: &[u8]) -> (u32, u32, Vec<u8>) {
    let image = image::load_from_memory_with_format(png, image::ImageFormat::Png)
        .expect("a PNG")
        .to_luma8();
    (image.width(), image.height(), image.into_raw())
}

/// Compare a picture with the pinned one, dot by dot. `REYIN_BLESS=1` writes it.
fn pinned(name: &str, png: &[u8]) {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden/demos")
        .join(format!("{name}.png"));
    if std::env::var_os("REYIN_BLESS").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, png).unwrap();
        return;
    }
    let want = std::fs::read(&path)
        .unwrap_or_else(|e| panic!("missing picture {name}: {e}; run with REYIN_BLESS=1"));
    let (w, h, got) = pixels_of(png);
    let (ww, wh, want) = pixels_of(&want);
    assert_eq!((w, h), (ww, wh), "picture {name}: the size changed");
    let different = got.iter().zip(&want).filter(|(a, b)| a != b).count();
    assert_eq!(different, 0, "picture {name}: {different} dots changed");
}

#[test]
fn each_demo_opens_with_its_documented_ids_name_and_size() {
    let want: [(DemoId, &str, [i32; 2], &[&str]); 3] = [
        (
            DemoId::Shipping,
            "Demo shipping label",
            [100_000, 150_000],
            &[
                "sender-block",
                "recipient-block",
                "tracking-barcode",
                "ship-date",
            ],
        ),
        (
            DemoId::Price,
            "Demo price tag",
            [50_000, 35_000],
            &["price", "promo-flag", "product-name", "sku-barcode"],
        ),
        (
            DemoId::Qr,
            "Demo QR label",
            [40_000, 40_000],
            &["tracking-qr", "qr-caption"],
        ),
    ];
    for (id, name, [w, l], ids) in want {
        let editor = super::editor(id).unwrap();
        let doc = editor.document();
        assert_eq!(doc.name, name);
        assert_eq!(
            (doc.media.size.width.0, doc.media.size.length.map(|l| l.0)),
            (w, Some(l))
        );
        assert_eq!(ids_of(&editor), ids, "{id:?}");
        // The window title shows the demo's name.
        assert_eq!(
            crate::title::window_title(&doc.name, false),
            format!("{name} - Reyin")
        );
    }
}

#[test]
fn each_demo_pins_the_instant_and_the_zone() {
    for id in ALL {
        let editor = super::editor(id).unwrap();
        let DateClock::Fixed { now, timezone } = editor.date_clock() else {
            panic!("{id:?} must pin the clock");
        };
        assert_eq!(now.unix_timestamp(), 1_772_442_000, "2026-03-02T09:00:00Z");
        assert!(
            std::ptr::eq(
                timezone,
                reyin_templates::RenderContext::timezone("Europe/London").unwrap()
            ),
            "Europe/London"
        );
    }
    // A document that is not a demo keeps the live clock.
    assert!(matches!(
        Editor::new(crate::test_label_document(40_000, 40_000)).date_clock(),
        DateClock::Live
    ));
}

#[test]
fn the_demo_values_are_the_documented_ones() {
    let shipping = super::editor(DemoId::Shipping).unwrap();
    assert_eq!(
        variable(&shipping, "sender"),
        json!("Sample Supply Co.\n1 Example Road, Demo Town")
    );
    assert_eq!(
        text_of(&shipping, "sender-block").lines().count(),
        2,
        "a two-line sender"
    );
    assert_eq!(
        text_of(&shipping, "recipient-block"),
        "Alex Example\n42 Sample Lane\nDemo City 00000"
    );
    assert_eq!(variable(&shipping, "tracking_no"), json!("DEMO-000123"));
    // The date element is drawn at the pinned instant, whatever the day is.
    let resolved =
        serde_json::to_string(&shipping.resolve(&DataRecord::new()).unwrap().document).unwrap();
    assert!(resolved.contains("02 Mar 2026"), "{resolved}");

    let price = super::editor(DemoId::Price).unwrap();
    assert_eq!(variable(&price, "promo"), json!(true));
    assert_eq!(variable(&price, "price"), json!(24.9));
    assert_eq!(text_of(&price, "price"), "24.90");
    assert_eq!(text_of(&price, "product-name"), "Sample canvas tote");
    assert_eq!(text_of(&price, "promo-flag"), "PROMO");

    let qr = super::editor(DemoId::Qr).unwrap();
    assert_eq!(
        variable(&qr, "link"),
        json!("https://example.com/demo/track/DEMO-000123")
    );
    assert_eq!(text_of(&qr, "qr-caption"), "Scan to track (demo)");
}

#[test]
fn each_demo_renders_its_golden_picture() {
    for (id, name) in [
        (DemoId::Shipping, "demo-shipping"),
        (DemoId::Price, "demo-price"),
        (DemoId::Qr, "demo-qr"),
    ] {
        pinned(name, &picture(&super::editor(id).unwrap()));
    }
}

/// The PROMO flag is in the picture: the same price label with `promo` off is a different one.
#[test]
fn the_price_demo_draws_the_promo_flag() {
    let mut price = super::editor(DemoId::Price).unwrap();
    let with = pixels_of(&picture(&price));
    price
        .apply(Command::SetVariable {
            name: "promo".into(),
            value: Some(json!(false)),
        })
        .unwrap();
    assert!(
        price
            .resolve(&DataRecord::new())
            .unwrap()
            .text_of("promo-flag")
            .is_none()
    );
    let without = pixels_of(&picture(&price));
    assert_eq!((with.0, with.1), (without.0, without.1));
    assert_ne!(with.2, without.2, "the flag changes the picture");
}

/// The date is part of the picture and the pinned clock decides it: the same document with
/// another clock is another picture.
#[test]
fn the_shipping_picture_holds_the_pinned_date() {
    let pinned_editor = super::editor(DemoId::Shipping).unwrap();
    let mut later = Editor::new(pinned_editor.document().clone());
    later.set_date_clock(DateClock::utc(
        time::OffsetDateTime::from_unix_timestamp(1_893_456_000).unwrap(),
    ));
    assert_ne!(
        pixels_of(&picture(&pinned_editor)).2,
        pixels_of(&picture(&later)).2
    );
}

#[test]
fn an_unknown_or_missing_demo_opens_nothing() {
    for query in [
        "capture=1&demo=nope",
        "capture=1&demo=",
        "capture=1&demo=Shipping",
        "capture=1&demo=../shipping",
        "capture=1&demo=shipping.reyin.json",
        "capture=1&demo=https://example.com/x",
        "capture=1&demo=%2e%2e%2fshipping",
        "capture=1&demo=nope&demo=qr",
        "capture=1",
    ] {
        let capture = parse_capture(query).unwrap();
        assert_eq!(capture.demo, None, "{query}");
        set_for_test(Some(capture));
        assert!(start_editor().is_none(), "{query}");
        assert!(!opens_demo(), "{query}");
        // The page starts with the sample label.
        in_runtime(move || {
            assert_eq!(crate::initial_editor().document().name, "sample", "{query}");
        });
    }
    // Without capture mode a demo parameter is never read.
    let off = parse_capture("demo=shipping");
    assert_eq!(off, None);
    set_for_test(off);
    assert!(start_editor().is_none());
    assert!(!opens_demo());
    in_runtime(|| assert_eq!(crate::initial_editor().document().name, "sample"));
    set_for_test(None);
}

#[test]
fn a_listed_demo_is_the_starting_label() {
    for (id, name) in [
        (DemoId::Shipping, "Demo shipping label"),
        (DemoId::Price, "Demo price tag"),
        (DemoId::Qr, "Demo QR label"),
    ] {
        set_for_test(Some(asking(Some(id))));
        assert!(opens_demo());
        in_runtime(move || {
            let editor = crate::initial_editor();
            assert_eq!(editor.document().name, name);
            assert!(matches!(editor.date_clock(), DateClock::Fixed { .. }));
        });
    }
    set_for_test(None);
    in_runtime(|| {
        assert!(matches!(
            crate::initial_editor().date_clock(),
            DateClock::Live
        ));
    });
}

/// Opening a demo goes through no code that keeps anything: the module names no storage, library,
/// recent-file or file function (source scan of the part before the tests).
#[test]
fn opening_a_demo_touches_no_library_recent_file_or_storage() {
    let source = include_str!("../demo.rs");
    let code = source.split("#[cfg(test)]").next().unwrap();
    for line in code.lines().filter(|l| !l.trim_start().starts_with("//")) {
        for word in [
            "storage",
            "library",
            "recent",
            "write_setting",
            "File",
            "fs::",
            "fetch",
            "web_sys",
            "LAST_SAVED",
            "mark_saved",
            "FILE_NOTE",
        ] {
            assert!(!line.contains(word), "{word} in `{line}`");
        }
    }
    // The only door from the page into the table is the enum key.
    assert!(code.contains("reyin_templates::demo::get(id.key())"));
    // The start path of the page asks the demo module before it reads any remembered size.
    let lib = include_str!("../../lib.rs");
    let start = lib.find("fn initial_editor()").unwrap();
    let body = &lib[start..][..lib[start..].find("\n}\n").unwrap()];
    assert!(
        body.find("capture::demo::start_editor()").unwrap()
            < body.find("remembered_label()").unwrap(),
        "the demo comes before the remembered size"
    );
}
