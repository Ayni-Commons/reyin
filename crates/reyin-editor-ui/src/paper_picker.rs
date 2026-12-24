//! The Paper button in the canvas toolbar (P-19): pick the paper the label will
//! be printed on, so the canvas and the Print screen show the design on it.
//! Display only: the printer never sees the paper. The choice is saved with
//! the label (`meta.paper`) as one undoable edit.

use dioxus::prelude::*;
use reyin_editor_core::Editor;
use reyin_editor_core::paper::{self, PaperGroup};
use reyin_model::paper::{PAPER_PHOTO_MAX_BYTES, PaperLook};

/// The picker tab: a built-in group, or Custom.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Tab {
    Group(PaperGroup),
    Custom,
}

impl Tab {
    fn name(self) -> &'static str {
        match self {
            Self::Group(g) => g.name(),
            Self::Custom => "Custom",
        }
    }
}

const TABS: [Tab; 4] = [
    Tab::Group(PaperGroup::Colours),
    Tab::Group(PaperGroup::Films),
    Tab::Group(PaperGroup::Patterns),
    Tab::Custom,
];

const TRIGGER_ID: &str = "paper-preview-trigger";
static OPEN: GlobalSignal<bool> = Signal::global(|| false);

pub(crate) fn close() {
    *OPEN.write() = false;
}

/// Whether the picker is open (Back closes it).
pub(crate) fn is_open() -> bool {
    *OPEN.peek()
}

fn dismiss() {
    close();
    crate::library_panel::focus_after_render(TRIGGER_ID);
}

/// The toolbar button and its picker.
#[component]
pub(crate) fn PaperButton(mut editor: Signal<Editor>) -> Element {
    let current = editor.read().document().meta.paper.clone();
    let style = paper::style(current.as_ref());
    let current_id = current
        .as_ref()
        .filter(|p| p.is_valid())
        .map_or("white".to_string(), |p| p.look.clone());
    let start = match paper::swatch(&current_id) {
        Some(s) => Tab::Group(s.group),
        None if current_id == "custom" => Tab::Custom,
        None => Tab::Group(PaperGroup::Colours),
    };
    let mut tab = use_signal(|| start);
    // The tab follows the paper when Undo or Redo changes it.
    use_effect(use_reactive!(|start| tab.set(start)));
    let mut note = use_signal(String::new);
    let custom_color = current
        .as_ref()
        .and_then(|p| p.color.clone())
        .filter(|c| reyin_model::paper::is_hex_color(c))
        .unwrap_or_else(|| "#ffffff".to_string());
    let has_photo = current.as_ref().is_some_and(|p| p.photo.is_some());
    let dot = paper_css(&style);
    // The current custom look to change, or a fresh one when the paper is a built-in
    // look or a malformed one from a file (so it can always be fixed).
    let custom_base = move || {
        editor
            .read()
            .document()
            .meta
            .paper
            .clone()
            .filter(|p| p.look == "custom" && p.is_valid())
            .unwrap_or_else(|| PaperLook::builtin("custom"))
    };

    let mut set = move |p: Option<PaperLook>| {
        // White is the same as no paper: keep files without a paper look small.
        let p = p.filter(|p| p.look != "white");
        editor.write().set_paper(p);
    };

    rsx! {
        div {
            class: "paper-menu",
            onkeydown: move |e| {
                if OPEN() && e.key() == Key::Escape {
                    e.stop_propagation();
                    dismiss();
                }
            },
            button {
                id: "{TRIGGER_ID}",
                r#type: "button",
                class: "paper-button",
                title: "Paper preview",
                "aria-label": "Paper preview: {style.name}",
                "aria-expanded": "{OPEN()}",
                "aria-controls": "paper-preview",
                onclick: move |_| {
                    if OPEN() { close(); } else { open_picker(); }
                },
                span { class: "paper-dot", style: "background:{dot};" }
                span { class: "paper-name", "{style.name}" }
            }
            div { id: "paper-preview", class: "paper-menu-body", role: "group", hidden: !OPEN(), "aria-labelledby": "paper-preview-title",
                h2 { id: "paper-preview-title", "Paper preview" }
                div { class: "paper-tabs", role: "group", "aria-label": "Kind of paper",
                    for t in TABS {
                        button {
                            r#type: "button",
                            class: if tab() == t { "paper-tab on" } else { "paper-tab" },
                            "aria-pressed": "{tab() == t}",
                            onclick: move |_| tab.set(t),
                            "{t.name()}"
                        }
                    }
                }
                match tab() {
                    Tab::Group(g) => rsx! {
                        div { class: "paper-grid", role: "group", "aria-label": "{g.name()}",
                            for s in paper::swatches().iter().filter(|s| s.group == g) {
                                button {
                                    key: "{s.id}",
                                    r#type: "button",
                                    class: if current_id == s.id { "paper-swatch on" } else { "paper-swatch" },
                                    "aria-pressed": "{current_id == s.id}",
                                    title: if s.low_contrast { "{s.name}: codes may not scan on this paper" } else { "{s.name}" },
                                    onclick: move |_| {
                                        set(Some(PaperLook::builtin(s.id)));
                                    },
                                    span {
                                        class: "paper-swatch-face",
                                        style: if let Some(sur) = s.surface { "background:{s.background_layers()},{sur};" } else { "background:{s.background};" },
                                    }
                                    span { "{s.name}" }
                                }
                            }
                        }
                    },
                    Tab::Custom => rsx! {
                        div { class: "paper-custom",
                            label { class: "paper-row",
                                span { "Colour" }
                                input {
                                    r#type: "color",
                                    value: "{custom_color}",
                                    onchange: move |e| {
                                        let mut p = custom_base();
                                        p.color = Some(e.value().to_lowercase());
                                        set(Some(p));
                                    },
                                }
                            }
                            div { class: "paper-row",
                                span { "Photo of my paper" }
                                if has_photo {
                                    button {
                                        r#type: "button",
                                        class: "secondary",
                                        onclick: move |_| {
                                            let mut p = custom_base();
                                            p.photo = None;
                                            set(Some(p));
                                        },
                                        "Remove photo"
                                    }
                                } else if cfg!(feature = "desktop") {
                                    button {
                                        r#type: "button",
                                        class: "secondary",
                                        onclick: move |_| {
                                            spawn(async move {
                                                match pick_photo().await {
                                                    Ok(Some(uri)) => {
                                                        let mut p = custom_base();
                                                        p.photo = Some(uri);
                                                        note.set(String::new());
                                                        set(Some(p));
                                                    }
                                                    Ok(None) => {}
                                                    Err(e) => note.set(e),
                                                }
                                            });
                                        },
                                        "Choose photo\u{2026}"
                                    }
                                } else {
                                    span { class: "paper-hint", "Available in the desktop app" }
                                }
                            }
                            if !note().is_empty() {
                                p { class: "paper-error", role: "alert", "{note}" }
                            }
                            p { class: "paper-hint", "The photo is kept inside the label file (at most 1 MB) and never uploaded." }
                        }
                    },
                }
                p { class: "paper-hint", "The paper appearance is saved with the label for preview." }
                div { class: "label-menu-foot",
                    button { class: "secondary", r#type: "button", onclick: move |_| dismiss(), "Done" }
                }
            }
        }
    }
}

trait SwatchLayers {
    /// The background without its final colour layer, so a surface can go under it.
    fn background_layers(&self) -> String;
}

impl SwatchLayers for paper::PaperSwatch {
    fn background_layers(&self) -> String {
        clear_layers(self.background)
    }
}

/// A background with its last (colour) layer turned into a gradient layer, so more
/// layers can follow it.
fn clear_layers(bg: &str) -> String {
    match bg.rfind("),") {
        Some(i) => {
            let (layers, color) = (&bg[..=i], &bg[i + 2..]);
            format!("{layers},linear-gradient({color},{color})")
        }
        None => format!("linear-gradient({bg},{bg})"),
    }
}

/// The paper CSS for the canvas and the Print screen: the paper over whatever
/// shows through it (clear film).
pub(crate) fn paper_css(style: &paper::PaperStyle) -> String {
    match &style.surface {
        Some(s) => format!("{},{s}", clear_layers(&style.background)),
        None => style.background.clone(),
    }
}

/// The warning shown when the label has a QR code or barcode and the paper is too
/// dark or busy for black codes to scan reliably. It never blocks printing.
pub(crate) const LOW_CONTRAST_WARNING: &str =
    "QR codes and barcodes may not scan on this paper (low contrast). Print a test label first.";

/// Whether the label has a QR code or a barcode that the paper could hide.
pub(crate) fn has_codes(doc: &reyin_model::label::LabelDocument) -> bool {
    use reyin_model::label::Element;
    doc.elements.iter().any(|e| {
        matches!(
            e,
            Element::Qr(_) | Element::Barcode(_) | Element::Matrix2d(_)
        )
    })
}

/// Open the Design paper preview from its button or the Print screen.
pub(crate) fn open_picker() {
    crate::label_menu::close();
    *OPEN.write() = true;
    crate::library_panel::focus_after_render(TRIGGER_ID);
}

/// The small note shown with the paper on the canvas and the Print screen.
pub(crate) fn preview_note(style: &paper::PaperStyle) -> &'static str {
    if style.white_ink {
        "White ink needs a ribbon printer \u{b7} preview only"
    } else {
        "Preview only \u{b7} not printed"
    }
}

/// The paper for the canvas or the Print screen: its style, its CSS background
/// (`default_bg` when the label names no paper, so labels look as before) and
/// whether to warn about codes. The last result is cached, so a large photo is
/// checked and formatted once rather than on every frame of a drag.
pub(crate) fn paper_view(
    doc: &reyin_model::label::LabelDocument,
    default_bg: &str,
) -> (paper::PaperStyle, String, bool) {
    use std::cell::RefCell;
    type Key = (String, Option<String>, usize, u64);
    thread_local! {
        static CACHE: RefCell<Option<(Key, paper::PaperStyle, String)>> = const { RefCell::new(None) };
    }
    let warn_for = |style: &paper::PaperStyle| style.low_contrast && has_codes(doc);
    let Some(p) = doc.meta.paper.as_ref() else {
        let style = paper::style(None);
        let warn = warn_for(&style);
        return (style, default_bg.to_string(), warn);
    };
    let key: Key = (
        p.look.clone(),
        p.color.clone(),
        p.photo.as_ref().map_or(0, String::len),
        p.photo.as_ref().map_or(0, |s| {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            let b = s.as_bytes();
            b[..b.len().min(256)].hash(&mut h);
            b[b.len().saturating_sub(256)..].hash(&mut h);
            h.finish()
        }),
    );
    let (style, css) = CACHE.with(|c| {
        if let Some((k, style, css)) = c.borrow().as_ref()
            && *k == key
        {
            return (style.clone(), css.clone());
        }
        let style = paper::style(Some(p));
        let css = paper_css(&style);
        *c.borrow_mut() = Some((key, style.clone(), css.clone()));
        (style, css)
    });
    let warn = warn_for(&style);
    (style, css, warn)
}

/// Desktop: ask for a photo of the paper and turn it into a small JPEG data URI.
#[cfg(feature = "desktop")]
async fn pick_photo() -> Result<Option<String>, String> {
    let Some(file) = rfd::AsyncFileDialog::new()
        .set_title("Choose a photo of your paper")
        .add_filter("Picture", &["jpg", "jpeg", "png"])
        .pick_file()
        .await
    else {
        return Ok(None);
    };
    if std::fs::metadata(file.path()).is_ok_and(|m| m.len() > PHOTO_FILE_MAX as u64) {
        return Err("That picture is larger than 40 MB. Choose a smaller one.".into());
    }
    let bytes = file.read().await;
    tokio::task::spawn_blocking(move || photo_uri(&bytes))
        .await
        .map_err(|e| e.to_string())?
        .map(Some)
}

#[cfg(not(feature = "desktop"))]
async fn pick_photo() -> Result<Option<String>, String> {
    Ok(None)
}

/// The largest file read as a photo (before it is scaled down).
const PHOTO_FILE_MAX: usize = 40 * 1024 * 1024;

/// Decode a PNG or JPEG photo, scale it to at most 1024 pixels on its long side and
/// store it as a JPEG data URI of at most 1 MB (smaller sizes are tried if needed).
#[cfg_attr(not(feature = "desktop"), allow(dead_code))]
pub(crate) fn photo_uri(bytes: &[u8]) -> Result<String, String> {
    use base64::Engine as _;
    use image::ImageReader;
    if bytes.len() > PHOTO_FILE_MAX {
        return Err("That picture is larger than 40 MB. Choose a smaller one.".into());
    }
    let mut reader = ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|_| "That file is not a picture Reyin can read.".to_string())?;
    if !matches!(
        reader.format(),
        Some(image::ImageFormat::Png | image::ImageFormat::Jpeg)
    ) {
        return Err("Choose a JPEG or PNG picture.".into());
    }
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(12_000);
    limits.max_image_height = Some(12_000);
    limits.max_alloc = Some(512 * 1024 * 1024);
    reader.limits(limits);
    let img = reader
        .decode()
        .map_err(|_| "That picture could not be read.".to_string())?;
    for side in [1024u32, 768, 512, 256] {
        let small = img.thumbnail(side, side).to_rgb8();
        let mut out = Vec::new();
        let enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 80);
        small
            .write_with_encoder(enc)
            .map_err(|_| "The picture could not be saved.".to_string())?;
        if out.len() <= PAPER_PHOTO_MAX_BYTES {
            return Ok(format!(
                "data:image/jpeg;base64,{}",
                base64::engine::general_purpose::STANDARD.encode(&out)
            ));
        }
    }
    Err("The picture is too detailed to keep under 1 MB.".into())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn clear_film_layers_put_the_surface_under_the_paper() {
        let s = paper::style(Some(&PaperLook::builtin("clear-box")));
        let css = paper_css(&s);
        assert!(css.ends_with("#b8895a"));
        assert!(css.contains("linear-gradient(rgba(255,255,255,.12),rgba(255,255,255,.12))"));
        assert_eq!(
            paper_css(&paper::style(Some(&PaperLook::builtin("yellow")))),
            "#ffe45c"
        );
    }

    #[test]
    fn a_photo_becomes_a_small_valid_jpeg_uri() {
        let img = image::RgbImage::from_fn(3000, 2000, |x, y| {
            image::Rgb([(x % 256) as u8, (y % 256) as u8, ((x + y) % 256) as u8])
        });
        let mut png = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let uri = photo_uri(&png).unwrap();
        assert!(reyin_model::paper::is_photo_uri(&uri));
        let mut p = PaperLook::builtin("custom");
        p.photo = Some(uri);
        assert!(p.is_valid());
    }

    #[test]
    fn qr_barcode_and_2d_codes_count_for_the_contrast_warning() {
        let preset = reyin_editor_core::library::builtin_presets()
            .into_iter()
            .find(|p| p.id == "key:ssh-62x62")
            .unwrap();
        let mut doc = preset.document;
        assert!(has_codes(&doc));
        doc.elements.clear();
        assert!(!has_codes(&doc));
        let dm: reyin_model::label::Element = serde_json::from_value(serde_json::json!({
            "type": "matrix2d", "id": "dm", "symbology": "datamatrix", "data": "x",
            "moduleUm": 500, "frame": {"x": 0, "y": 0, "w": 10000, "h": 10000}
        }))
        .unwrap();
        doc.elements.push(dm);
        assert!(has_codes(&doc));
        doc.meta.paper = Some(PaperLook::builtin("red"));
        let (style, css, warn) = paper_view(&doc, "#fff");
        assert!(warn && style.low_contrast);
        assert_eq!(css, "#e2484a");
        doc.meta.paper = None;
        let (_, css, warn) = paper_view(&doc, "#fff");
        assert_eq!(css, "#fff", "a label with no paper looks as before");
        assert!(!warn);
    }

    #[test]
    fn a_non_picture_or_other_format_is_refused() {
        assert!(photo_uri(b"not a picture").is_err());
        let gif = b"GIF89a\x01\x00\x01\x00\x00\x00\x00;";
        assert!(photo_uri(gif).is_err());
    }
}
