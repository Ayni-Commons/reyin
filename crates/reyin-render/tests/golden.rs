//! Pixel-exact golden tests: every element type at 152, 203, 300 and 600 dpi.
//!
//! Goldens live in `tests/golden/` and are regenerated only with
//! `REYIN_BLESS=1 cargo test -p reyin-render --test golden`. Rendering is
//! deterministic (bundled fonts, pinned `now`), so a diff is a real regression.

#![allow(clippy::unwrap_used)]
#![allow(clippy::expect_used)]

mod common;

use std::path::PathBuf;

use reyin_model::geometry::{Rect, Rotation};
use reyin_model::label::*;
use reyin_model::units::Um;
use reyin_render::{FontSet, PreviewOptions, Renderer};

use common::*;

fn common(id: &str, x: i32, y: i32, w: i32, h: i32) -> ElementCommon {
    ElementCommon {
        id: id.into(),
        frame: Rect {
            x: Um(x),
            y: Um(y),
            w: Um(w),
            h: Um(h),
        },
        rotation: Rotation::R0,
        locked: false,
        hidden: false,
        print_if: None,
    }
}

fn text(id: &str, x: i32, y: i32, w: i32, h: i32, body: &str, pt: f32) -> Element {
    Element::Text(TextElement {
        common: common(id, x, y, w, h),
        text: body.into(),
        font: None,
        size_pt: pt,
        weight: 400,
        italic: false,
        underline: false,
        strikethrough: false,
        align: HAlign::Left,
        valign: VAlign::Top,
        line_spacing: 1.0,
        fit: TextFit::None,
        invert: false,
        runs: Vec::new(),
    })
}

/// One of every element type on a 60x110 mm label.
fn elements_doc() -> LabelDocument {
    let m = label_media(60, 110);
    let els = vec![
        text("title", 3000, 2000, 54_000, 8000, "Element showcase", 16.0),
        text(
            "weights",
            3000,
            10_000,
            54_000,
            7000,
            "Regular weight text at 10 pt",
            10.0,
        ),
        Element::Text(TextElement {
            common: common("bold", 3000, 17_000, 54_000, 6000),
            text: "Bold weight".into(),
            font: None,
            size_pt: 10.0,
            weight: 700,
            italic: false,
            underline: false,
            strikethrough: false,
            align: HAlign::Left,
            valign: VAlign::Top,
            line_spacing: 1.0,
            fit: TextFit::None,
            invert: false,
            runs: Vec::new(),
        }),
        Element::Text(TextElement {
            common: common("italic", 3000, 23_000, 54_000, 6000),
            text: "Italic".into(),
            font: None,
            size_pt: 10.0,
            weight: 400,
            italic: true,
            underline: false,
            strikethrough: false,
            align: HAlign::Left,
            valign: VAlign::Top,
            line_spacing: 1.0,
            fit: TextFit::None,
            invert: false,
            runs: Vec::new(),
        }),
        Element::Text(TextElement {
            common: common("inverted", 3000, 29_000, 25_000, 6000),
            text: "Inverted".into(),
            font: None,
            size_pt: 10.0,
            weight: 400,
            italic: false,
            underline: false,
            strikethrough: false,
            align: HAlign::Center,
            valign: VAlign::Middle,
            line_spacing: 1.0,
            fit: TextFit::None,
            invert: true,
            runs: Vec::new(),
        }),
        Element::Date(DateElement {
            common: common("date", 3000, 36_000, 25_000, 6000),
            format: "dd/MM/yyyy".into(),
            offset: Some("+3d".into()),
            timezone: None,
            style: TextStyle::default(),
        }),
        Element::Counter(CounterElement {
            common: common("counter", 30_000, 36_000, 25_000, 6000),
            name: "serial".into(),
            start: 42,
            step: 1,
            pad: 5,
            prefix: "SN-".into(),
            suffix: "-X".into(),
            style: TextStyle::default(),
        }),
        Element::Line(LineElement {
            common: common("line", 3000, 43_000, 20_000, 10_000),
            x2: Um(20_000),
            y2: Um(10_000),
            thickness_um: Um(500),
        }),
        Element::Rect(RectElement {
            common: common("rect", 30_000, 43_000, 12_000, 10_000),
            stroke_um: Um(400),
            fill: Fill::None,
            corner_radius_um: Um(1500),
        }),
        Element::Rect(RectElement {
            common: common("rectfill", 44_000, 43_000, 12_000, 10_000),
            stroke_um: Um(400),
            fill: Fill::Black,
            corner_radius_um: Um(0),
        }),
        Element::Rect(RectElement {
            common: common("recthatch", 30_000, 55_000, 12_000, 10_000),
            stroke_um: Um(400),
            fill: Fill::Hatch,
            corner_radius_um: Um(0),
        }),
        Element::Ellipse(EllipseElement {
            common: common("ellipse", 44_000, 55_000, 12_000, 10_000),
            stroke_um: Um(400),
            fill: Fill::None,
        }),
        Element::Ellipse(EllipseElement {
            common: common("ellipsefill", 30_000, 67_000, 12_000, 10_000),
            stroke_um: Um(400),
            fill: Fill::Hatch,
        }),
        Element::Text(TextElement {
            common: ElementCommon {
                rotation: Rotation::R90,
                ..common("rotated", 47_000, 67_000, 10_000, 10_000)
            },
            text: "R90".into(),
            font: None,
            size_pt: 8.0,
            weight: 400,
            italic: false,
            underline: false,
            strikethrough: false,
            align: HAlign::Left,
            valign: VAlign::Top,
            line_spacing: 1.0,
            fit: TextFit::None,
            invert: false,
            runs: Vec::new(),
        }),
        Element::Qr(QrElement {
            common: common("qr", 3000, 55_000, 20_000, 20_000),
            payload: serde_json::json!({"format": "url", "url": "https://example.com/x"}),
            ecc: Ecc::M,
            min_module_um: Um(400),
            version: None,
            logo: None,
        }),
        Element::Image(ImageElement {
            common: common("imgpng", 3000, 77_000, 20_000, 10_000),
            source: "sha256:png".into(),
            fit: ImageFit::Contain,
            dither: None,
            threshold: None,
        }),
        Element::Image(ImageElement {
            common: common("imgsvg", 30_000, 79_000, 26_000, 8000),
            source: "sha256:svg".into(),
            fit: ImageFit::Contain,
            dither: None,
            threshold: None,
        }),
        Element::Barcode(BarcodeElement {
            common: common("gs1", 3000, 88_000, 54_000, 8000),
            symbology: Symbology1d::Gs1_128,
            data: "(01)00614141999996".into(),
            module_um: Um(300),
            height_um: Um(6000),
            human_readable: HumanReadable::Below,
            check_digit: false,
            gs1: true,
        }),
        Element::Barcode(BarcodeElement {
            common: common("code128", 3000, 97_000, 54_000, 8000),
            symbology: Symbology1d::Code128,
            data: "REYIN-OK".into(),
            module_um: Um(330),
            height_um: Um(8000),
            human_readable: HumanReadable::Below,
            check_digit: false,
            gs1: false,
        }),
    ];
    doc("elements", &m, els)
}

fn golden_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/golden")
}

fn golden_png(name: &str, dpi: u16, make: impl FnOnce() -> Vec<u8>) {
    let path = golden_dir().join(format!("{name}_{dpi}.png"));
    if std::env::var_os("REYIN_BLESS").is_some() {
        std::fs::create_dir_all(golden_dir()).expect("golden dir");
        std::fs::write(&path, make()).expect("bless golden");
        return;
    }
    let expected = std::fs::read(&path).unwrap_or_else(|e| {
        panic!(
            "missing golden {} ({e}); regenerate with REYIN_BLESS=1 cargo test -p reyin-render --test golden",
            path.display()
        )
    });
    assert_eq!(
        expected,
        make(),
        "golden {} differs; review and re-bless if intentional",
        path.display()
    );
}

fn render_case(name: &str, dpi: u16, document: LabelDocument) {
    let renderer = Renderer::new(FontSet::bundled());
    let mut assets = MemAssets::default();
    assets.0.insert("sha256:png".into(), tiny_png());
    assets
        .0
        .insert("sha256:svg".into(), tiny_svg().as_bytes().to_vec());
    let media = common::media(
        document.media.size.width.0 / 1000,
        document
            .media
            .size
            .length
            .map(|l| l.0 / 1000)
            .unwrap_or(110),
        dpi,
    );
    let device = device(media, dpi);
    let layout = renderer
        .layout(&document, &assets, &device, NOW)
        .unwrap_or_else(|e| panic!("{name}@{dpi}dpi layout: {e}"));
    let mut layout = layout;
    layout.page.index = 0;
    golden_png(name, dpi, || {
        renderer
            .preview_png(
                &layout,
                PreviewOptions {
                    scale: 1,
                    guides: true,
                    show_unprintable: true,
                },
            )
            .expect("preview")
    });
}

#[test]
fn elements_at_all_dpis() {
    for dpi in [152u16, 203, 300, 600] {
        render_case("elements", dpi, elements_doc());
    }
}

/// A run over the first occurrence of `part` in `body`, counted in characters.
fn run_on(body: &str, part: &str) -> TextRun {
    let at = body.find(part).expect("part of the text");
    TextRun {
        start: body[..at].chars().count() as u32,
        len: part.chars().count() as u32,
        weight: None,
        italic: None,
        underline: None,
        strikethrough: None,
    }
}

/// A part of a text and the style to give it.
type StyledPart<'a> = (&'a str, fn(&mut TextRun));

/// A text element with styled runs; `runs` pairs a part of the text with its style.
fn styled(
    id: &str,
    frame: (i32, i32, i32, i32),
    body: &str,
    pt: f32,
    runs: &[StyledPart<'_>],
) -> TextElement {
    let (x, y, w, h) = frame;
    TextElement {
        common: common(id, x, y, w, h),
        text: body.into(),
        font: None,
        size_pt: pt,
        weight: 400,
        italic: false,
        underline: false,
        strikethrough: false,
        align: HAlign::Left,
        valign: VAlign::Top,
        line_spacing: 1.0,
        fit: TextFit::None,
        invert: false,
        runs: runs
            .iter()
            .map(|(part, set)| {
                let mut run = run_on(body, part);
                set(&mut run);
                run
            })
            .collect(),
    }
}

/// Styled runs on a 60x40 mm label: the four styles in one line, a
/// wrapped centred text, a shrunk one, an inverted one, and an underline that
/// crosses a bold/regular boundary.
fn runs_doc() -> LabelDocument {
    fn bold(run: &mut TextRun) {
        run.weight = Some(700);
    }
    fn italic(run: &mut TextRun) {
        run.italic = Some(true);
    }
    fn underline(run: &mut TextRun) {
        run.underline = Some(true);
    }
    fn strike(run: &mut TextRun) {
        run.strikethrough = Some(true);
    }
    fn bold_italic(run: &mut TextRun) {
        run.weight = Some(700);
        run.italic = Some(true);
    }
    let m = label_media(60, 40);
    let els = vec![
        Element::Text(styled(
            "mixed",
            (3000, 2000, 54_000, 5000),
            "Bold italic under strike plain both",
            8.0,
            &[
                ("Bold", bold),
                ("italic", italic),
                ("under", underline),
                ("strike", strike),
                ("both", bold_italic),
            ],
        )),
        Element::Text(TextElement {
            align: HAlign::Center,
            fit: TextFit::Wrap,
            ..styled(
                "wrap",
                (3000, 8000, 44_000, 12_000),
                "Wrapped and centred, with a bold middle that spans a line break and an italic end",
                8.0,
                &[
                    ("bold middle that spans a line break", bold),
                    ("italic end", italic),
                ],
            )
        }),
        Element::Text(TextElement {
            fit: TextFit::Shrink,
            ..styled(
                "shrink",
                (3000, 21_000, 30_000, 5000),
                "Shrinks to fit with bold inside it",
                14.0,
                &[("bold", bold)],
            )
        }),
        Element::Text(TextElement {
            align: HAlign::Center,
            valign: VAlign::Middle,
            invert: true,
            ..styled(
                "invert",
                (3000, 27_000, 30_000, 5000),
                "Inverted bold part",
                9.0,
                &[("bold", bold), ("part", underline)],
            )
        }),
        Element::Text(TextElement {
            underline: true,
            ..styled(
                "underline",
                (3000, 33_000, 54_000, 5000),
                "Underlined bold and regular",
                9.0,
                &[("bold", bold)],
            )
        }),
    ];
    let mut d = doc("runs", &m, els);
    d.schema_version = TEXT_RUNS_SCHEMA_VERSION;
    d
}

#[test]
fn text_runs_at_all_dpis() {
    let d = runs_doc();
    assert_eq!(d.validate(), Vec::<String>::new());
    for dpi in [152u16, 203, 300, 600] {
        render_case("runs", dpi, d.clone());
    }
}

/// Slanted italic at the edges (see the renderer spec, rule 3): an italic word
/// ending at the right edge of a right-aligned frame (its lean is drawn past the
/// frame) and of a clipped frame (cut at the frame), an italic last letter in a
/// left-aligned text (drawn whole), and italic letters against tall upright ones.
#[test]
fn italic_run_edges() {
    fn italic(run: &mut TextRun) {
        run.italic = Some(true);
    }
    let m = label_media(60, 40);
    let els = vec![
        Element::Text(TextElement {
            align: HAlign::Right,
            ..styled(
                "right",
                (3000, 2000, 40_000, 8000),
                "ends in staff",
                16.0,
                &[("staff", italic)],
            )
        }),
        Element::Text(TextElement {
            align: HAlign::Right,
            fit: TextFit::Clip,
            ..styled(
                "clip",
                (3000, 11_000, 40_000, 8000),
                "clipped staff",
                16.0,
                &[("staff", italic)],
            )
        }),
        Element::Text(styled(
            "left",
            (3000, 20_000, 40_000, 8000),
            "left staff",
            16.0,
            &[("staff", italic)],
        )),
        Element::Text(styled(
            "touch",
            (3000, 29_000, 54_000, 8000),
            "fl fH f| df lf",
            16.0,
            &[
                ("f", italic),
                ("fH", italic),
                ("f|", italic),
                ("df", italic),
                ("lf", italic),
            ],
        )),
    ];
    let mut d = doc("italicedges", &m, els);
    // Slant only the first letter of each pair in the last line.
    if let Element::Text(touch) = &mut d.elements[3] {
        for run in &mut touch.runs {
            run.len = 1;
        }
    }
    d.schema_version = TEXT_RUNS_SCHEMA_VERSION;
    assert_eq!(d.validate(), Vec::<String>::new());
    for dpi in [203u16, 600] {
        render_case("runs_italic_edges", dpi, d.clone());
    }
}

/// A QR with a logo overlay at 203 dpi.
#[test]
fn qr_with_logo() {
    let m = label_media(40, 30);
    let qr_payload = serde_json::json!({"format": "url", "url": "https://example.com/logo"});
    let d = doc(
        "qrlogo",
        &m,
        vec![Element::Qr(QrElement {
            common: common("qr", 5000, 5000, 30_000, 22_000),
            payload: qr_payload,
            ecc: Ecc::Q,
            min_module_um: Um(400),
            version: None,
            logo: Some("sha256:logo".into()),
        })],
    );
    let renderer = Renderer::new(FontSet::bundled());
    let mut assets = MemAssets::default();
    assets.0.insert("sha256:logo".into(), tiny_png());
    let media = media(40, 30, 203);
    let device = device(media, 203);
    let layout = renderer.layout(&d, &assets, &device, NOW).expect("layout");
    golden_png("qr_logo", 203, || {
        renderer
            .preview_png(
                &layout,
                PreviewOptions {
                    scale: 1,
                    guides: false,
                    show_unprintable: false,
                },
            )
            .expect("preview")
    });
}

/// Guides and unprintable shading at 203 dpi.
#[test]
fn guides_preview() {
    let m = label_media(50, 30);
    let d = doc(
        "guides",
        &m,
        vec![text("t", 5000, 5000, 30_000, 10_000, "Guides", 12.0)],
    );
    let renderer = Renderer::new(FontSet::bundled());
    let assets = MemAssets::default();
    let media = media(50, 30, 203);
    let device = device(media, 203);
    let layout = renderer.layout(&d, &assets, &device, NOW).expect("layout");
    for (name, opts) in [
        ("plain", PreviewOptions::default()),
        (
            "guides",
            PreviewOptions {
                scale: 2,
                guides: true,
                show_unprintable: false,
            },
        ),
        (
            "unprintable",
            PreviewOptions {
                scale: 1,
                guides: true,
                show_unprintable: true,
            },
        ),
    ] {
        golden_png(name, 203, || {
            renderer.preview_png(&layout, opts).expect("preview")
        });
    }
}
