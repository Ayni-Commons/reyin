//! Insertion of printable images and bundled icons into label documents.

use base64::{Engine as _, engine::general_purpose::STANDARD};
use dioxus::prelude::*;
use reyin_editor_core::Editor;
use reyin_model::label::{self, Element as LabelElement};
use std::io::Cursor;

const MAX_IMPORT_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Picker {
    Image,
    Icons,
}

pub(crate) static PICKER: GlobalSignal<Option<Picker>> = Signal::global(|| None);

#[derive(Clone, Copy, PartialEq)]
struct Icon {
    id: &'static str,
    tags: &'static str,
    name: &'static str,
    category: &'static str,
    png: &'static [u8],
}

macro_rules! icons {
    ($(($name:literal, $category:literal, $file:literal)),* $(,)?) => {
        &[$(Icon { id: $file, tags: "", name: $name, category: $category, png: include_bytes!(
            concat!("../assets/label-icons/", $file, ".png")
        ) }),*]
    }
}

const PAGE_SIZE: usize = 48;
const SUGGESTED_ICONS: &[&str] = &[
    "bootstrap-tag-fill",
    "bootstrap-box-seam",
    "bootstrap-check-circle-fill",
    "bootstrap-exclamation-triangle-fill",
    "bootstrap-recycle",
    "bootstrap-lock-fill",
    "tabler-wifi",
    "lucide-utensils",
    "lucide-apple",
];
const SHAPE_ICONS: &[&str] = &[
    "arrow-left",
    "arrow-right",
    "arrow-up",
    "arrow-down",
    "triangle",
    "diamond",
    "hexagon",
    "star",
];
const ICONS: &[Icon] = icons![
    ("Desktop computer", "IT", "tabler-device-desktop"),
    ("Server", "IT", "tabler-server"),
    ("Processor", "IT", "tabler-cpu"),
    ("Database", "IT", "tabler-database"),
    ("Terminal", "IT", "tabler-terminal"),
    ("USB", "IT", "tabler-usb"),
    ("Apple", "Food", "lucide-apple"),
    ("Carrot", "Food", "lucide-carrot"),
    ("Coffee", "Food", "lucide-coffee"),
    ("Utensils", "Food", "lucide-utensils"),
    ("Wheat", "Food", "lucide-wheat"),
    ("Milk", "Food", "lucide-milk"),
    ("Fish", "Food", "lucide-fish"),
    ("Egg", "Food", "lucide-egg"),
    ("Shield lock", "Security", "bootstrap-shield-lock"),
    ("Padlock", "Security", "bootstrap-lock-fill"),
    ("Key", "Security", "bootstrap-key-fill"),
    ("Warning", "Security", "bootstrap-exclamation-triangle-fill"),
    ("Box", "General", "bootstrap-box-seam"),
    ("Tag", "General", "bootstrap-tag-fill"),
    ("Check", "General", "bootstrap-check-circle-fill"),
    ("Information", "General", "bootstrap-info-circle-fill"),
    ("Arrow up", "General", "bootstrap-arrow-up"),
    ("Recycle", "General", "bootstrap-recycle"),
    ("Router", "Networking", "tabler-router"),
    ("Network", "Networking", "tabler-network"),
    ("Wi-Fi", "Networking", "tabler-wifi"),
];

fn lucide_icons() -> impl Iterator<Item = Icon> {
    const CATALOG: &str = include_str!("../assets/label-icons/lucide-catalog.tsv");
    const PACK: &[u8] = include_bytes!("../assets/label-icons/lucide-catalog.bin");
    CATALOG.lines().filter_map(|row| {
        let mut fields = row.split('\t');
        let (id, name, category, tags) = (
            fields.next()?,
            fields.next()?,
            fields.next()?,
            fields.next()?,
        );
        let offset: usize = fields.next()?.parse().ok()?;
        let len: usize = fields.next()?.parse().ok()?;
        let png = PACK.get(offset..offset.checked_add(len)?)?;
        Some(Icon {
            id,
            name,
            category,
            tags,
            png,
        })
    })
}

fn suggested_icons(shapes: bool) -> Vec<Icon> {
    if shapes {
        let mut icons = lucide_icons()
            .filter(|icon| SHAPE_ICONS.contains(&icon.id))
            .collect::<Vec<_>>();
        icons.sort_by_key(|icon| SHAPE_ICONS.iter().position(|id| *id == icon.id));
        icons
    } else {
        SUGGESTED_ICONS
            .iter()
            .filter_map(|id| ICONS.iter().find(|icon| icon.id == *id).copied())
            .collect()
    }
}

impl Icon {
    fn categories(self) -> impl Iterator<Item = &'static str> {
        self.category.split('|')
    }

    fn matches(self, category: &str, search: &str) -> bool {
        (category == "All" || self.categories().any(|name| name == category))
            && (search.is_empty()
                || self.id.contains(search)
                || self.name.to_lowercase().contains(search)
                || self.tags.contains(search))
    }
}

fn normalize_image(bytes: &[u8]) -> Result<Vec<u8>, String> {
    if bytes.len() as u64 > MAX_IMPORT_BYTES {
        return Err("Choose an image smaller than 8 MiB.".into());
    }
    let mut reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|_| "Reyin could not read the image format.")?;
    if !matches!(
        reader.format(),
        Some(image::ImageFormat::Png | image::ImageFormat::Jpeg)
    ) {
        return Err("Choose a PNG or JPEG image.".into());
    }
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    limits.max_alloc = Some(80 * 1024 * 1024);
    reader.limits(limits);
    let picture = reader
        .decode()
        .map_err(|_| "That image is damaged or too large.")?;
    for side in [1024, 768, 512, 256] {
        let mut png = Cursor::new(Vec::new());
        picture
            .thumbnail(side, side)
            .write_to(&mut png, image::ImageFormat::Png)
            .map_err(|_| "Reyin could not save the image.")?;
        let png = png.into_inner();
        if png.len() <= label::MAX_EMBEDDED_IMAGE_BYTES {
            return Ok(png);
        }
    }
    Err("Reyin could not fit this image within the label's size limit.".into())
}

fn insert(editor: &mut Editor, name: &str, png: &[u8]) -> Result<usize, String> {
    let mut doc = editor.document().clone();
    reyin_editor_core::store::prune_embedded_images(&mut doc);
    let id = label::image_asset_id(png);
    std::sync::Arc::make_mut(&mut doc.meta.images)
        .entry(id.clone())
        .or_insert_with(|| STANDARD.encode(png));
    label::decode_embedded_images(&doc.meta.images).map_err(str::to_owned)?;
    doc.schema_version = doc.schema_version.max(label::EMBEDDED_IMAGE_SCHEMA_VERSION);
    let index = doc.elements.len();
    let element_id = editor.unique_id(if name == "Image" { "image" } else { "icon" });
    let area = crate::safe_area::area_of(&doc);
    let width = area.w.0.clamp(1, 15_000);
    let height = doc
        .media
        .size
        .length
        .map_or(15_000, |_| area.h.0.clamp(1, 15_000));
    let mut element: LabelElement = serde_json::from_value(serde_json::json!({
        "type": "image",
        "id": element_id,
        "frame": {"x": 0, "y": 0, "w": width, "h": height},
        "source": id,
        "fit": "contain",
    }))
    .map_err(|_| "Reyin could not create the Image element.")?;
    crate::fit::place_in_free_area(&doc, &mut element, |_| true)?;
    doc.elements.push(element);
    if let Some(problem) = doc.validate().into_iter().next() {
        return Err(problem);
    }
    editor.apply_image_edit(doc).map_err(|e| e.to_string())?;
    Ok(index)
}

fn select_inserted(selected: Signal<Option<usize>>, index: usize) {
    crate::canvas::selection::publish(selected, crate::canvas::selection::Selection::single(index));
}

/// A short selection from the offline catalog, used by the Design tool rail.
#[component]
pub(crate) fn SuggestedIcons(
    mut editor: Signal<Editor>,
    selected: Signal<Option<usize>>,
    #[props(default)] shapes: bool,
) -> Element {
    let icons = use_hook(move || suggested_icons(shapes));
    rsx! {
        IconTiles {
            icons,
            class: "label-icon-grid rail-icon-grid",
            on_pick: move |icon: Icon| {
                let added = insert(&mut editor.write(), icon.name, icon.png);
                match added {
                    Ok(index) => {
                        select_inserted(selected, index);
                        crate::shell::finish_rail_insert();
                    }
                    Err(error) => {
                        crate::ui::toast::push(crate::ui::toast::ToastKind::Warning, error);
                    }
                }
            },
        }
        if !shapes {
            button {
                class: "small",
                r#type: "button",
                onclick: move |_| *PICKER.write() = Some(Picker::Icons),
                "Open full library"
            }
        }
    }
}

#[component]
fn IconTiles(icons: Vec<Icon>, class: &'static str, on_pick: EventHandler<Icon>) -> Element {
    rsx! {
        div { class,
            for icon in icons {
                button {
                    key: "{icon.id}",
                    r#type: "button",
                    title: "{icon.name}",
                    onclick: move |_| on_pick.call(icon),
                    img { src: "data:image/png;base64,{STANDARD.encode(icon.png)}", alt: "" }
                    span { "{icon.name}" }
                }
            }
        }
    }
}

#[component]
pub(crate) fn ImagePicker(editor: Signal<Editor>, selected: Signal<Option<usize>>) -> Element {
    let Some(picker) = PICKER() else {
        return rsx! {};
    };
    rsx! { PickerDialog { editor, selected, picker } }
}

#[component]
fn PickerDialog(
    editor: Signal<Editor>,
    selected: Signal<Option<usize>>,
    picker: Picker,
) -> Element {
    let mut note = use_signal(String::new);
    let mut category = use_signal(|| "All".to_string());
    let mut search = use_signal(String::new);
    let mut page = use_signal(|| 0usize);
    let mut info_open = use_signal(|| false);
    let catalog = use_hook(|| {
        ICONS
            .iter()
            .copied()
            .chain(lucide_icons())
            .collect::<std::rc::Rc<[_]>>()
    });
    let categories = use_hook(|| {
        catalog
            .iter()
            .copied()
            .flat_map(Icon::categories)
            .collect::<std::collections::BTreeSet<_>>()
    });
    let category_value = category();
    let query = search().trim().to_lowercase();
    let matching: Vec<_> = if picker == Picker::Icons {
        catalog
            .iter()
            .copied()
            .filter(|icon| icon.matches(&category_value, &query))
            .collect()
    } else {
        Vec::new()
    };
    let page_count = matching.len().div_ceil(PAGE_SIZE);
    let current_page = page().min(page_count.saturating_sub(1));
    let start = current_page * PAGE_SIZE;
    #[cfg(not(any(feature = "desktop", kind_mobile)))]
    let mut revision = use_signal(|| 0u64);
    let add = move |title: &str, png: &[u8]| {
        let mut editor = editor;
        let mut note = note;
        let result = insert(&mut editor.write(), title, png);
        match result {
            Ok(index) => {
                select_inserted(selected, index);
                *PICKER.write() = None;
                crate::shell::finish_rail_insert();
            }
            Err(error) => note.set(error),
        }
    };
    let title = match picker {
        Picker::Image => "Add image",
        Picker::Icons => "Icon Library",
    };
    let image_picker = if matches!(picker, Picker::Image) {
        #[cfg(feature = "desktop")]
        {
            rsx! {
                button {
                    r#type: "button",
                    onclick: move |_| {
                        let document = editor.peek().document().id;
                        spawn(async move {
                            let Some(file) = rfd::AsyncFileDialog::new()
                                .set_title("Add an image")
                                .add_filter("PNG or JPEG", &["png", "jpg", "jpeg"])
                                .pick_file().await else { return };
                            let path = file.path().to_path_buf();
                            let result = tokio::task::spawn_blocking(move || {
                                let bytes = crate::storage::read_bounded_file(&path, MAX_IMPORT_BYTES)?;
                                normalize_image(&bytes)
                            }).await.map_err(|_| "Reyin could not read the image.".to_string())
                                .and_then(std::convert::identity);
                            if editor.peek().document().id != document { return; }
                            match result {
                                Ok(png) => add("Image", &png),
                                Err(error) => note.set(error),
                            }
                        });
                    },
                    "Choose a PNG or JPEG"
                }
            }
        }
        // The phone's web view never answers a file input, so the native picker is used.
        #[cfg(all(not(feature = "desktop"), kind_mobile))]
        {
            rsx! {
                button {
                    r#type: "button",
                    onclick: move |_| {
                        let document = editor.peek().document().id;
                        spawn(async move {
                            let result = match crate::mobile_native::pick_image().await {
                                Ok(crate::mobile_native::PickOutcome::Closed) => return,
                                Ok(crate::mobile_native::PickOutcome::File(file)) => {
                                    normalize_image(&file.bytes)
                                }
                                Err(message) => Err(message),
                            };
                            if editor.peek().document().id != document {
                                return;
                            }
                            match result {
                                Ok(png) => add("Image", &png),
                                Err(error) => note.set(error),
                            }
                        });
                    },
                    "Choose a PNG or JPEG"
                }
            }
        }
        #[cfg(not(any(feature = "desktop", kind_mobile)))]
        {
            rsx! {
                label { "Choose a PNG or JPEG",
                    input {
                        key: "{revision}",
                        r#type: "file",
                        accept: "image/png,image/jpeg",
                        onchange: move |event| {
                            let Some(file) = event.files().into_iter().next() else { return };
                            let document = editor.peek().document().id;
                            spawn(async move {
                                let result = if file.size() > MAX_IMPORT_BYTES {
                                    Err("Choose an image smaller than 8 MiB.".into())
                                } else {
                                    file.read_bytes().await
                                        .map_err(|_| "Reyin could not read the file.".to_string())
                                        .and_then(|bytes| normalize_image(&bytes))
                                };
                                if editor.peek().document().id != document {
                                    return;
                                }
                                revision += 1;
                                match result {
                                    Ok(png) => add("Image", &png),
                                    Err(error) => note.set(error),
                                }
                            });
                        }
                    }
                }
            }
        }
    } else {
        rsx! {}
    };
    let dialog_class: &'static str = if picker == Picker::Icons {
        "icon-library-dialog"
    } else {
        ""
    };
    let dialog_focus: Option<&'static str> =
        (picker == Picker::Icons).then_some("label-icon-search");
    rsx! {
        crate::ui::dialog::Dialog {
            id: "label-image-picker",
            title: title.to_string(),
            class: dialog_class,
            focus_id: dialog_focus,
            on_close: move |_| *PICKER.write() = None,
            header_actions: (picker == Picker::Icons).then(|| rsx! {
                button {
                    class: "icon-button icon-license-button",
                    r#type: "button",
                    "aria-label": "Icon sources and licenses",
                    "aria-expanded": "{info_open()}",
                    "aria-controls": "label-icon-licenses",
                    title: "Icon sources and licenses",
                    onclick: move |_| { info_open.toggle(); },
                    crate::ui::icons::Info {}
                }
            }),
            match picker {
                Picker::Image => image_picker,
                Picker::Icons => rsx! {
                    section {
                        id: "label-icon-licenses",
                        class: "icon-license-text",
                        hidden: !info_open(),
                        tabindex: "0",
                        "aria-labelledby": "label-icon-license-title",
                        h3 { id: "label-icon-license-title", "Icon sources and licenses" }
                        pre { {include_str!("../public/label-icon-licenses.txt")} }
                    }
                    div { class: "label-icon-filters",
                        label { "Search icons",
                            input { id: "label-icon-search", r#type: "search", value: "{search}", oninput: move |e| {
                                page.set(0);
                                search.set(e.value());
                            } }
                        }
                        label { "Category",
                            select { value: "{category}", onchange: move |e| {
                                page.set(0);
                                category.set(e.value());
                            },
                                option { value: "All", "All" }
                                for name in categories {
                                    option { key: "{name}", value: "{name}", "{name}" }
                                }
                            }
                        }
                    }
                    if matching.is_empty() {
                        p { class: "hint", "No icons match." }
                    } else {
                        div { class: "row", role: "group", "aria-label": "Icon results",
                            button { r#type: "button", disabled: current_page == 0, onclick: move |_| page.set(page().saturating_sub(1)), "Previous" }
                            span { role: "status", "{current_page + 1} of {page_count} · {matching.len()} icons" }
                            button { r#type: "button", disabled: current_page + 1 >= page_count, onclick: move |_| page.set((page() + 1).min(page_count.saturating_sub(1))), "Next" }
                        }
                    }
                    IconTiles {
                        icons: matching.into_iter().skip(start).take(PAGE_SIZE).collect::<Vec<_>>(),
                        class: "label-icon-grid",
                        on_pick: move |icon: Icon| add(icon.name, icon.png),
                    }
                },
            }
            if !note().is_empty() {
                p { role: "alert", "{note}" }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The phone's web view answers a file input with no file, so none may be drawn there; the
    /// browser needs one.
    #[test]
    fn the_image_picker_draws_a_file_input_only_where_it_works() {
        fn app() -> Element {
            let editor = use_signal(|| Editor::new(crate::test_label_document(40_000, 30_000)));
            let selected = use_signal(|| None::<usize>);
            rsx! { PickerDialog { editor, selected, picker: Picker::Image } }
        }
        let mut dom = VirtualDom::new(app);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(html.contains("Choose a PNG or JPEG"), "{html}");
        let input = html.contains("type=\"file\"");
        assert_eq!(
            input,
            cfg!(not(any(feature = "desktop", kind_mobile))),
            "{html}"
        );
    }

    use reyin_editor_core::{
        DataRecord,
        store::{label_from_json, label_to_json},
    };
    use reyin_model::media::DpiChoice;

    #[test]
    fn each_suggestion_maps_to_a_bundled_printable_icon() {
        for (shapes, expected) in [(false, SUGGESTED_ICONS), (true, SHAPE_ICONS)] {
            let icons = suggested_icons(shapes);
            let ids: Vec<_> = icons.iter().map(|icon| icon.id).collect();
            assert_eq!(ids, expected);
            assert!(
                icons
                    .iter()
                    .all(|icon| icon.png.starts_with(b"\x89PNG\r\n\x1a\n"))
            );
        }
    }

    #[test]
    fn the_pinned_lucide_catalog_is_complete_and_matches_upstream_categories() {
        let icons: Vec<_> = lucide_icons().collect();
        assert_eq!(icons.len(), 2151);
        let mut ids = std::collections::HashSet::new();
        for icon in &icons {
            assert!(ids.insert(icon.id));
            assert!(icon.png.starts_with(b"\x89PNG\r\n\x1a\n"));
        }
        assert!(
            icons
                .iter()
                .any(|icon| icon.id == "utensils" && icon.matches("Food", "flatware"))
        );
    }

    #[test]
    fn deleting_an_image_reclaims_saved_space_without_breaking_undo() {
        let doc =
            reyin_editor_core::library::blank_document("Image quota", 40, 40).expect("blank label");
        let mut editor = Editor::new(doc);
        for icon in &ICONS[..3] {
            let index = insert(&mut editor, icon.name, icon.png).expect("insert icon");
            assert_eq!(editor.document().meta.images.len(), 1);
            editor.delete_element(index).expect("delete icon");
            let saved = label_from_json(&label_to_json(editor.document())).expect("saved label");
            assert!(saved.meta.images.is_empty());
            assert!(editor.undo().is_some());
            assert!(!editor.document().meta.images.is_empty());
            assert!(editor.redo().is_some());
        }
    }

    #[test]
    fn images_and_icons_survive_undo_files_and_print_rasterization() {
        let blank =
            reyin_editor_core::library::blank_document("Image test", 40, 40).expect("blank label");
        let mut editor = Editor::new(blank);
        let icon = &ICONS[0];
        let png = normalize_image(icon.png).expect("read bundled icon");
        let before = editor.document().elements.len();
        let inserted = insert(&mut editor, icon.name, &png).expect("insert image");
        assert_eq!(inserted, before);
        assert_eq!(editor.document().meta.images.len(), 1);
        let chosen_dpi = DpiChoice::Fixed(reyin_model::units::Dpi { x: 300, y: 300 });
        editor.set_dpi_choice(chosen_dpi);
        assert!(editor.undo().is_some());
        assert_eq!(editor.document().media.dpi, chosen_dpi);
        assert!(editor.document().meta.images.is_empty());
        assert!(editor.redo().is_some());
        let mut clip = crate::canvas::selection::CanvasClipboard::default();
        assert!(crate::actions::canvas::copy_selection(
            &editor,
            &[inserted],
            &mut clip
        ));
        let blank = reyin_editor_core::library::blank_document("Paste target", 40, 40)
            .expect("blank label");
        let mut destination = Editor::new(blank);
        assert_eq!(
            crate::actions::canvas::paste_selection(&mut destination, &mut clip),
            [0]
        );
        assert_eq!(
            destination.document().meta.images,
            editor.document().meta.images
        );
        assert!(destination.undo().is_some());
        assert!(destination.document().meta.images.is_empty());
        let saved = label_to_json(editor.document());
        let reopened = label_from_json(&saved).expect("reopen image label");
        assert_eq!(&reopened, editor.document());
        let mut reloaded = Editor::new(reopened);
        for dpi in [203, 300] {
            reloaded.set_dpi_choice(DpiChoice::Fixed(reyin_model::units::Dpi { x: dpi, y: dpi }));
            let resolved = reloaded.resolve(&DataRecord::new()).expect("resolve image");
            let print = crate::render_print_png(&resolved).expect("raster for Print");
            let preview = crate::preview_png(&resolved).expect("raster for preview");
            assert!(print == preview, "preview and print agree");
            let pixels = image::load_from_memory(&print).expect("PNG").to_luma8();
            assert!(pixels.pixels().any(|p| p.0[0] < 64));
        }
    }
}
