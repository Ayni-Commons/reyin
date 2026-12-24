//! Proof that the property inspector works: for every element type, the same
//! `ElementPatch` the inspector's handlers send changes the resolved document
//! and the picture, and undo puts it back. The inspector component itself is
//! mounted for every type too, so a panic while drawing its fields is caught.

use crate::palette::{self, Kind};
use crate::props_panel::{
    bars_for_frame_h, draws, frame_h_for_bars, line_box, line_end, mm_to_um, settle, with_frame,
};
use dioxus::prelude::*;
use reyin_editor_core::{Command, DataRecord, DateClock, Editor, ElementPatch, ElementProps};
use reyin_model::label::{Element as LabelElement, Fill, HumanReadable, Symbology1d};
use reyin_model::units::Um;
use time::macros::datetime;

// --- Event-driven component tests -------------------------------------------------
// Dioxus 0.7's public test-event constructors are behind the dioxus-html
// "serialize" feature, which this crate does not enable. The tests implement the
// public event-data traits and an HtmlEventConverter, then dispatch through the
// VirtualDom runtime. This exercises the real components, not copies of them.

use dioxus::dioxus_core::{AttributeValue, ElementId, Mutation};
use dioxus::html::{
    AnimationData, CancelData, ClipboardData, Code, CompositionData, DragData, FileData, FocusData,
    FormData, FormValue, HasFileData, HasFocusData, HasFormData, HasKeyboardData,
    HtmlEventConverter, ImageData, Key, KeyboardData, Location, MediaData, Modifiers,
    ModifiersInteraction, MountedData, MouseData, PlatformEventData, PointerData, ResizeData,
    ScrollData, SelectionData, ToggleData, TouchData, TransitionData, VisibleData, WheelData,
};
use std::rc::Rc;

enum RawEvent {
    Form(String),
    Key {
        key: Key,
        composing: bool,
    },
    Focus,
    #[cfg_attr(not(feature = "native-api"), allow(dead_code))]
    Mounted(String),
    /// A drag event as a renderer (the desktop's or the web's) would hand it over: its own
    /// concrete data type, not `DragData` itself.
    #[cfg(feature = "native-api")]
    Drag(TestDrag),
}

struct TestConverter;

impl HtmlEventConverter for TestConverter {
    fn convert_form_data(&self, event: &PlatformEventData) -> FormData {
        let value = match event.downcast::<RawEvent>() {
            Some(RawEvent::Form(value)) => value.clone(),
            _ => String::new(),
        };
        FormData::new(TestFormData { value })
    }
    fn convert_keyboard_data(&self, event: &PlatformEventData) -> KeyboardData {
        let (key, composing) = match event.downcast::<RawEvent>() {
            Some(RawEvent::Key { key, composing }) => (key.clone(), *composing),
            _ => (Key::Unidentified, false),
        };
        KeyboardData::new(TestKey(key, composing))
    }
    fn convert_focus_data(&self, _event: &PlatformEventData) -> FocusData {
        FocusData::new(TestFocus)
    }
    fn convert_animation_data(&self, _: &PlatformEventData) -> AnimationData {
        unimplemented!()
    }
    fn convert_cancel_data(&self, _: &PlatformEventData) -> CancelData {
        unimplemented!()
    }
    fn convert_clipboard_data(&self, _: &PlatformEventData) -> ClipboardData {
        unimplemented!()
    }
    fn convert_composition_data(&self, _: &PlatformEventData) -> CompositionData {
        unimplemented!()
    }
    fn convert_drag_data(&self, event: &PlatformEventData) -> DragData {
        // Upstream assumption: every drag-named DOM event is mapped to `EventData::Drag` and
        // wrapped by the renderer in its own concrete type before dispatch (dioxus-desktop uses
        // `DesktopFileDragEvent`, which is private). The conversion is therefore total for
        // `dragover`/`drop`/`dragleave`; this test type stands in for the renderer's own.
        #[cfg(feature = "native-api")]
        {
            match event.downcast::<RawEvent>() {
                Some(RawEvent::Drag(drag)) => DragData::new(drag.clone()),
                _ => DragData::new(TestDrag::default()),
            }
        }
        #[cfg(not(feature = "native-api"))]
        {
            let _ = event;
            unimplemented!()
        }
    }
    fn convert_image_data(&self, _: &PlatformEventData) -> ImageData {
        unimplemented!()
    }
    fn convert_media_data(&self, _: &PlatformEventData) -> MediaData {
        unimplemented!()
    }
    fn convert_mounted_data(&self, event: &PlatformEventData) -> MountedData {
        let label = match event.downcast::<RawEvent>() {
            Some(RawEvent::Mounted(label)) => label.clone(),
            _ => String::new(),
        };
        MountedData::new(TestMounted(label))
    }
    fn convert_mouse_data(&self, _: &PlatformEventData) -> MouseData {
        MouseData::new(TestMouse)
    }
    fn convert_pointer_data(&self, _: &PlatformEventData) -> PointerData {
        unimplemented!()
    }
    fn convert_resize_data(&self, _: &PlatformEventData) -> ResizeData {
        unimplemented!()
    }
    fn convert_scroll_data(&self, _: &PlatformEventData) -> ScrollData {
        unimplemented!()
    }
    fn convert_selection_data(&self, _: &PlatformEventData) -> SelectionData {
        unimplemented!()
    }
    fn convert_toggle_data(&self, _: &PlatformEventData) -> ToggleData {
        unimplemented!()
    }
    fn convert_touch_data(&self, _: &PlatformEventData) -> TouchData {
        unimplemented!()
    }
    fn convert_transition_data(&self, _: &PlatformEventData) -> TransitionData {
        unimplemented!()
    }
    fn convert_visible_data(&self, _: &PlatformEventData) -> VisibleData {
        unimplemented!()
    }
    fn convert_wheel_data(&self, _: &PlatformEventData) -> WheelData {
        unimplemented!()
    }
}

thread_local! {
    /// The labels of the elements that were asked to take focus, oldest first (this thread).
    static FOCUS_LOG: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// An element the test "mounted": a request to focus it is written to the focus log, so a test can
/// assert that a component asks for focus (a headless tree has no focus of its own).
struct TestMounted(String);

impl dioxus::html::RenderedElementBacking for TestMounted {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
    fn set_focus(
        &self,
        focus: bool,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = dioxus::html::MountedResult<()>>>> {
        if focus {
            FOCUS_LOG.with(|log| log.borrow_mut().push(self.0.clone()));
        }
        Box::pin(async { Ok(()) })
    }
}

/// The focus requests since the last call (this thread), oldest first.
#[cfg_attr(not(feature = "native-api"), allow(dead_code))]
pub(crate) fn take_focus_requests() -> Vec<String> {
    FOCUS_LOG.with(|log| std::mem::take(&mut *log.borrow_mut()))
}

/// The "mounted" event of the element called `label`, as a renderer would send it.
#[cfg_attr(not(feature = "native-api"), allow(dead_code))]
pub(crate) fn mounted_event(label: &str) -> dioxus::dioxus_core::Event<dyn std::any::Any> {
    let platform = PlatformEventData::new(Box::new(RawEvent::Mounted(label.to_string())));
    dioxus::dioxus_core::Event::new(Rc::new(platform), true).into_any()
}

pub(crate) fn install_test_converter() {
    use std::sync::Once;
    static ONCE: Once = Once::new();
    ONCE.call_once(|| dioxus::html::set_event_converter(Box::new(TestConverter)));
}

struct TestFormData {
    value: String,
}
impl HasFileData for TestFormData {
    fn files(&self) -> Vec<FileData> {
        Vec::new()
    }
}
impl HasFormData for TestFormData {
    fn value(&self) -> String {
        self.value.clone()
    }
    fn valid(&self) -> bool {
        true
    }
    fn values(&self) -> Vec<(String, FormValue)> {
        Vec::new()
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

pub(crate) fn form_event(value: &str) -> dioxus::dioxus_core::Event<dyn std::any::Any> {
    let platform = PlatformEventData::new(Box::new(RawEvent::Form(value.to_string())));
    dioxus::dioxus_core::Event::new(Rc::new(platform), true).into_any()
}

/// A plain primary-button click at the origin: all a test needs of a mouse event.
struct TestMouse;
impl dioxus::html::point_interaction::InteractionLocation for TestMouse {
    fn client_coordinates(&self) -> dioxus::html::geometry::ClientPoint {
        Default::default()
    }
    fn screen_coordinates(&self) -> dioxus::html::geometry::ScreenPoint {
        Default::default()
    }
    fn page_coordinates(&self) -> dioxus::html::geometry::PagePoint {
        Default::default()
    }
}
impl dioxus::html::point_interaction::InteractionElementOffset for TestMouse {
    fn element_coordinates(&self) -> dioxus::html::geometry::ElementPoint {
        Default::default()
    }
}
impl ModifiersInteraction for TestMouse {
    fn modifiers(&self) -> Modifiers {
        Modifiers::empty()
    }
}
impl dioxus::html::point_interaction::PointerInteraction for TestMouse {
    fn trigger_button(&self) -> Option<dioxus::html::input_data::MouseButton> {
        Some(dioxus::html::input_data::MouseButton::Primary)
    }
    fn held_buttons(&self) -> dioxus::html::input_data::MouseButtonSet {
        Default::default()
    }
}
impl dioxus::html::HasMouseData for TestMouse {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// A click, as a renderer would send it.
pub(crate) fn click_event() -> dioxus::dioxus_core::Event<dyn std::any::Any> {
    let platform = PlatformEventData::new(Box::new(RawEvent::Focus));
    dioxus::dioxus_core::Event::new(Rc::new(platform), true).into_any()
}

struct TestFocus;
impl HasFocusData for TestFocus {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

fn focus_event() -> dioxus::dioxus_core::Event<dyn std::any::Any> {
    let platform = PlatformEventData::new(Box::new(RawEvent::Focus));
    dioxus::dioxus_core::Event::new(Rc::new(platform), true).into_any()
}

struct TestKey(Key, bool);
impl ModifiersInteraction for TestKey {
    fn modifiers(&self) -> Modifiers {
        Modifiers::empty()
    }
}
impl HasKeyboardData for TestKey {
    fn key(&self) -> Key {
        self.0.clone()
    }
    fn code(&self) -> Code {
        Code::ArrowUp
    }
    fn location(&self) -> Location {
        Location::Standard
    }
    fn is_auto_repeating(&self) -> bool {
        false
    }
    fn is_composing(&self) -> bool {
        self.1
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

pub(crate) fn key_event(key: Key) -> dioxus::dioxus_core::Event<dyn std::any::Any> {
    key_event_with_composition(key, false)
}

fn key_event_with_composition(
    key: Key,
    composing: bool,
) -> dioxus::dioxus_core::Event<dyn std::any::Any> {
    let platform = PlatformEventData::new(Box::new(RawEvent::Key { key, composing }));
    dioxus::dioxus_core::Event::new(Rc::new(platform), true).into_any()
}

/// A drag event's data as a renderer hands it over: a concrete type of the renderer, not
/// `DragData`. The desktop's own type is private, so the test converter plays its part.
#[cfg(feature = "native-api")]
#[derive(Clone, Default)]
pub(crate) struct TestDrag {
    /// The dropped files: path and size, as the desktop's native drag handler reports them.
    pub(crate) files: Vec<(std::path::PathBuf, u64)>,
}

#[cfg(feature = "native-api")]
impl ModifiersInteraction for TestDrag {
    fn modifiers(&self) -> Modifiers {
        Modifiers::empty()
    }
}

#[cfg(feature = "native-api")]
impl dioxus::html::InteractionLocation for TestDrag {
    fn client_coordinates(&self) -> dioxus::html::geometry::ClientPoint {
        dioxus::html::geometry::ClientPoint::new(0.0, 0.0)
    }

    fn screen_coordinates(&self) -> dioxus::html::geometry::ScreenPoint {
        dioxus::html::geometry::ScreenPoint::new(0.0, 0.0)
    }

    fn page_coordinates(&self) -> dioxus::html::geometry::PagePoint {
        dioxus::html::geometry::PagePoint::new(0.0, 0.0)
    }
}

#[cfg(feature = "native-api")]
impl dioxus::html::InteractionElementOffset for TestDrag {
    fn element_coordinates(&self) -> dioxus::html::geometry::ElementPoint {
        dioxus::html::geometry::ElementPoint::new(0.0, 0.0)
    }
}

#[cfg(feature = "native-api")]
impl dioxus::html::PointerInteraction for TestDrag {
    fn trigger_button(&self) -> Option<dioxus::html::input_data::MouseButton> {
        None
    }

    fn held_buttons(&self) -> dioxus::html::input_data::MouseButtonSet {
        dioxus::html::input_data::MouseButtonSet::default()
    }
}

#[cfg(feature = "native-api")]
impl HasFileData for TestDrag {
    fn files(&self) -> Vec<FileData> {
        self.files
            .iter()
            .cloned()
            .map(|(path, size)| FileData::new(TestFile { path, size }))
            .collect()
    }
}

#[cfg(feature = "native-api")]
impl dioxus::html::HasDataTransferData for TestDrag {
    fn data_transfer(&self) -> dioxus::html::DataTransfer {
        dioxus::html::DataTransfer::new(TestTransfer)
    }
}

#[cfg(feature = "native-api")]
impl dioxus::html::HasMouseData for TestDrag {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

#[cfg(feature = "native-api")]
impl dioxus::html::HasDragData for TestDrag {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// One file of a test drop. Nothing reads it: a drop's path is only a hint for the file dialog.
#[cfg(feature = "native-api")]
struct TestFile {
    path: std::path::PathBuf,
    size: u64,
}

#[cfg(feature = "native-api")]
struct NoStream;

#[cfg(feature = "native-api")]
impl futures_core::Stream for NoStream {
    type Item = Result<dioxus::html::bytes::Bytes, dioxus::dioxus_core::CapturedError>;

    fn poll_next(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        std::task::Poll::Ready(None)
    }
}

#[cfg(feature = "native-api")]
impl dioxus::html::NativeFileData for TestFile {
    fn name(&self) -> String {
        self.path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    fn size(&self) -> u64 {
        self.size
    }

    fn last_modified(&self) -> u64 {
        0
    }

    fn path(&self) -> std::path::PathBuf {
        self.path.clone()
    }

    fn content_type(&self) -> Option<String> {
        None
    }

    fn read_bytes(
        &self,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<
                    Output = Result<dioxus::html::bytes::Bytes, dioxus::dioxus_core::CapturedError>,
                > + 'static,
        >,
    > {
        Box::pin(async {
            Err(dioxus::dioxus_core::CapturedError::msg(
                "a test drop is never read",
            ))
        })
    }

    fn read_string(
        &self,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = Result<String, dioxus::dioxus_core::CapturedError>>
                + 'static,
        >,
    > {
        Box::pin(async {
            Err(dioxus::dioxus_core::CapturedError::msg(
                "a test drop is never read",
            ))
        })
    }

    fn byte_stream(
        &self,
    ) -> std::pin::Pin<
        Box<
            dyn futures_core::Stream<
                    Item = Result<dioxus::html::bytes::Bytes, dioxus::dioxus_core::CapturedError>,
                > + Send
                + 'static,
        >,
    > {
        Box::pin(NoStream)
    }

    fn inner(&self) -> &dyn std::any::Any {
        self
    }
}

#[cfg(feature = "native-api")]
struct TestTransfer;

#[cfg(feature = "native-api")]
impl dioxus::html::NativeDataTransfer for TestTransfer {
    fn get_data(&self, _: &str) -> Option<String> {
        None
    }

    fn set_data(&self, _: &str, _: &str) -> Result<(), String> {
        Ok(())
    }

    fn clear_data(&self, _: Option<&str>) -> Result<(), String> {
        Ok(())
    }

    fn effect_allowed(&self) -> String {
        "all".into()
    }

    fn set_effect_allowed(&self, _: &str) {}

    fn drop_effect(&self) -> String {
        "none".into()
    }

    fn set_drop_effect(&self, _: &str) {}

    fn files(&self) -> Vec<FileData> {
        Vec::new()
    }
}

/// A drag event as the renderer dispatches it: the platform wrapper around the renderer's own
/// data, which the converter turns into `DragData` for the listener.
#[cfg(feature = "native-api")]
pub(crate) fn drag_event(
    files: &[(std::path::PathBuf, u64)],
) -> dioxus::dioxus_core::Event<dyn std::any::Any> {
    let platform = PlatformEventData::new(Box::new(RawEvent::Drag(TestDrag {
        files: files.to_vec(),
    })));
    dioxus::dioxus_core::Event::new(Rc::new(platform), true).into_any()
}

/// A harness with a NumberField whose value the test drives by events.
fn number_field_dom() -> (VirtualDom, ElementId) {
    fn app() -> Element {
        let mut value = use_signal(|| 7.1f64);
        let mut calls = use_signal(|| 0u32);
        rsx! {
            crate::inspector::fields::NumberField {
                id: "num-test",
                label: "X",
                value: Some(value()),
                step: 0.5,
                min: -100.0,
                max: 100.0,
                unit: "mm",
                on_value: move |v: f64| {
                    value.set(v);
                    calls += 1;
                },
            }
            div { id: "num-out", "value={value()} calls={calls()}" }
        }
    }
    let mut dom = VirtualDom::new(app);
    let edits = dom.rebuild_to_vec();
    let id = element_id(&edits, "num-test");
    (dom, id)
}

/// The element id that received the static id attribute wanted.
pub(crate) fn element_id(edits: &dioxus::dioxus_core::Mutations, wanted: &str) -> ElementId {
    for edit in &edits.edits {
        if let Mutation::SetAttribute {
            name,
            value: AttributeValue::Text(value),
            id,
            ..
        } = edit
            && *name == "id"
            && value == wanted
        {
            return *id;
        }
    }
    panic!("no element with id {wanted} in the render");
}

/// The latest value set for an attribute of the element in this render.
fn attribute(
    edits: &dioxus::dioxus_core::Mutations,
    id: ElementId,
    wanted: &str,
) -> Option<String> {
    let mut found = None;
    for edit in &edits.edits {
        if let Mutation::SetAttribute {
            name,
            value: AttributeValue::Text(value),
            id: target,
            ..
        } = edit
            && *target == id
            && *name == wanted
        {
            found = Some(value.clone());
        }
    }
    found
}

/// The pinned date clock of the Inspector tests: a wall clock would let a Date
/// element change between the before and after pictures across midnight.
fn pinned_clock() -> DateClock {
    DateClock::utc(datetime!(2026-03-04 12:00:00 UTC))
}

/// An editor on a 100 x 150 mm label holding only one element of `kind` (index 0).
fn with_one(kind: Kind) -> Editor {
    let mut ed =
        Editor::new(crate::test_label_document(100_000, 150_000)).with_date_clock(pinned_clock());
    while !ed.document().elements.is_empty() {
        ed.delete_element(0).expect("clear");
    }
    palette::add(&mut ed, kind).expect("add");
    ed
}

fn picture(ed: &Editor) -> Vec<u8> {
    crate::preview_png(&ed.resolve(&DataRecord::new()).expect("resolves")).expect("draws")
}

/// What the inspector's `change` helper does: edit the element's props, send
/// them, then let `settle` keep the label drawable. Returns the message shown, if any.
fn edit_props_msg(ed: &mut Editor, f: &dyn Fn(&mut ElementProps)) -> Option<String> {
    let was_drawing = draws(ed, None).is_ok();
    let mut p = ElementProps::of(&ed.document().elements[0]).expect("has props");
    f(&mut p);
    ed.apply(Command::PatchElement {
        index: 0,
        patch: ElementPatch::Props(p),
    })
    .expect("patch applies");
    settle(ed, 0, None, true, was_drawing)
}

fn edit_props(ed: &mut Editor, f: &dyn Fn(&mut ElementProps)) {
    let msg = edit_props_msg(ed, f);
    assert_eq!(msg, None, "the edit was refused");
}

/// Run `edit`, check the picture changed and the document no longer equals the
/// old one, then undo and check both came back.
fn assert_edit_shows(what: &str, ed: &mut Editor, edit: &dyn Fn(&mut Editor)) {
    let (doc_before, pic_before) = (ed.document().elements.clone(), picture(ed));
    edit(ed);
    assert_ne!(
        ed.document().elements,
        doc_before,
        "{what}: document unchanged"
    );
    assert_ne!(picture(ed), pic_before, "{what}: picture unchanged");
    // An edit may be several undo steps (the frame grows to fit): undo until it is back.
    for _ in 0..4 {
        if ed.document().elements == doc_before {
            break;
        }
        ed.undo().expect("undo");
    }
    assert_eq!(
        ed.document().elements,
        doc_before,
        "{what}: undo restores the document"
    );
    assert_eq!(picture(ed), pic_before, "{what}: undo restores the picture");
}

#[test]
fn position_and_size_move_and_resize_every_kind() {
    for kind in [
        Kind::Text,
        Kind::Qr,
        Kind::Barcode,
        Kind::Rect,
        Kind::Ellipse,
        Kind::Line,
        Kind::Date,
        Kind::Counter,
    ] {
        let mut ed = with_one(kind);
        assert_edit_shows(&format!("{kind:?} X/Y"), &mut ed, &|ed| {
            let mut f = ed.document().elements[0].common().frame;
            f.x = mm_to_um(30.0);
            f.y = mm_to_um(40.0);
            ed.apply(Command::PatchElement {
                index: 0,
                patch: ElementPatch::Frame { frame: f },
            })
            .expect("frame");
        });
    }
    // Width and height change what a rectangle draws.
    let mut ed = with_one(Kind::Rect);
    assert_edit_shows("rect size", &mut ed, &|ed| {
        let mut f = ed.document().elements[0].common().frame;
        f.w = mm_to_um(40.0);
        f.h = mm_to_um(30.0);
        ed.apply(Command::PatchElement {
            index: 0,
            patch: ElementPatch::Frame { frame: f },
        })
        .expect("frame");
    });
    assert_edit_shows("rotation", &mut ed, &|ed| {
        ed.apply(Command::PatchElement {
            index: 0,
            patch: ElementPatch::Rotation {
                rotation: reyin_model::geometry::Rotation::R90,
            },
        })
        .expect("rotate");
    });
}

#[test]
fn line_thickness_length_and_angle() {
    let mut ed = with_one(Kind::Line);
    assert_edit_shows("line thickness", &mut ed, &|ed| {
        edit_props(ed, &|p| {
            if let ElementProps::Line { thickness_um, .. } = p {
                *thickness_um = mm_to_um(1.5)
            }
        })
    });
    // Length and angle: the inspector sends one UpdateElement with the new end point and box.
    for (what, len, deg) in [("length", 35.0, 0.0), ("angle", 20.0, 90.0)] {
        assert_edit_shows(&format!("line {what}"), &mut ed, &|ed| {
            let Some(LabelElement::Line(mut l)) = ed.document().elements.first().cloned() else {
                panic!("a line")
            };
            let (ex, ey) = line_end(len, deg);
            l.x2 = ex;
            l.y2 = ey;
            (l.common.frame.w, l.common.frame.h) = line_box(ex, ey);
            ed.apply(Command::UpdateElement {
                index: 0,
                element: LabelElement::Line(l),
            })
            .expect("update line");
        });
    }
}

#[test]
fn rectangle_and_ellipse_stroke_fill_and_radius() {
    let mut r = with_one(Kind::Rect);
    assert_edit_shows("rect stroke", &mut r, &|ed| {
        edit_props(ed, &|p| {
            if let ElementProps::Rect { stroke_um, .. } = p {
                *stroke_um = mm_to_um(2.0)
            }
        })
    });
    assert_edit_shows("rect fill", &mut r, &|ed| {
        edit_props(ed, &|p| {
            if let ElementProps::Rect { fill, .. } = p {
                *fill = Fill::Black
            }
        })
    });
    assert_edit_shows("rect corner radius", &mut r, &|ed| {
        edit_props(ed, &|p| {
            if let ElementProps::Rect {
                corner_radius_um, ..
            } = p
            {
                *corner_radius_um = mm_to_um(4.0)
            }
        })
    });
    let mut e = with_one(Kind::Ellipse);
    assert_edit_shows("ellipse stroke", &mut e, &|ed| {
        edit_props(ed, &|p| {
            if let ElementProps::Ellipse { stroke_um, .. } = p {
                *stroke_um = mm_to_um(2.0)
            }
        })
    });
    assert_edit_shows("ellipse fill", &mut e, &|ed| {
        edit_props(ed, &|p| {
            if let ElementProps::Ellipse { fill, .. } = p {
                *fill = Fill::Black
            }
        })
    });
}

#[test]
fn barcode_data_symbology_module_height_and_readable_text() {
    let mut ed = with_one(Kind::Barcode);
    assert_edit_shows("barcode data", &mut ed, &|ed| {
        edit_props(ed, &|p| {
            if let ElementProps::Barcode { data, .. } = p {
                *data = "87654321".into()
            }
        })
    });
    assert_edit_shows("barcode type", &mut ed, &|ed| {
        edit_props(ed, &|p| {
            if let ElementProps::Barcode { symbology, .. } = p {
                *symbology = Symbology1d::Code39
            }
        })
    });
    assert_edit_shows("barcode bar width", &mut ed, &|ed| {
        edit_props(ed, &|p| {
            if let ElementProps::Barcode { module_um, .. } = p {
                *module_um = mm_to_um(0.4)
            }
        })
    });
    // The inspector's "Bar height" field: bar height and frame height move together.
    assert_edit_shows("barcode bar height", &mut ed, &|ed| {
        let Some(LabelElement::Barcode(mut b)) = ed.document().elements.first().cloned() else {
            panic!("a barcode")
        };
        b.height_um = mm_to_um(6.0);
        b.common.frame.h = frame_h_for_bars(b.height_um, b.human_readable);
        ed.apply(Command::UpdateElement {
            index: 0,
            element: LabelElement::Barcode(b),
        })
        .expect("update");
    });
    assert_edit_shows("barcode readable text", &mut ed, &|ed| {
        edit_props(ed, &|p| {
            if let ElementProps::Barcode { human_readable, .. } = p {
                *human_readable = if *human_readable == HumanReadable::Below {
                    HumanReadable::None
                } else {
                    HumanReadable::Below
                }
            }
        })
    });
}

#[test]
fn date_format_and_offset() {
    let mut ed = with_one(Kind::Date);
    assert_edit_shows("date format", &mut ed, &|ed| {
        edit_props(ed, &|p| {
            if let ElementProps::Date { format, .. } = p {
                *format = "yyyy".into()
            }
        })
    });
    assert_edit_shows("date offset", &mut ed, &|ed| {
        edit_props(ed, &|p| {
            if let ElementProps::Date { offset, .. } = p {
                *offset = Some("+400d".into())
            }
        })
    });
    assert_edit_shows("date time zone", &mut ed, &|ed| {
        edit_props(ed, &|p| {
            if let ElementProps::Date { timezone, .. } = p {
                *timezone = Some("Pacific/Kiritimati".into())
            }
        })
    });
}

#[test]
fn counter_start_step_pad_prefix_and_suffix() {
    let mut ed = with_one(Kind::Counter);
    for (what, f) in [
        (
            "start",
            Box::new(|p: &mut ElementProps| {
                if let ElementProps::Counter { start, .. } = p {
                    *start = 57
                }
            }) as Box<dyn Fn(&mut ElementProps)>,
        ),
        (
            "digits",
            Box::new(|p: &mut ElementProps| {
                if let ElementProps::Counter { pad, .. } = p {
                    *pad = 9
                }
            }),
        ),
        (
            "text before",
            Box::new(|p: &mut ElementProps| {
                if let ElementProps::Counter { prefix, .. } = p {
                    *prefix = "A-".into()
                }
            }),
        ),
        (
            "text after",
            Box::new(|p: &mut ElementProps| {
                if let ElementProps::Counter { suffix, .. } = p {
                    *suffix = "/9".into()
                }
            }),
        ),
    ] {
        assert_edit_shows(&format!("counter {what}"), &mut ed, &|ed| {
            edit_props(ed, &*f)
        });
    }
    // Step only matters from the second label on: the value must reach the document.
    edit_props(&mut ed, &|p| {
        if let ElementProps::Counter { step, .. } = p {
            *step = 5
        }
    });
    let Some(ElementProps::Counter { step, .. }) = ElementProps::of(&ed.document().elements[0])
    else {
        panic!("counter")
    };
    assert_eq!(step, 5);
}

#[test]
fn text_content_style_and_layout() {
    let mut ed = with_one(Kind::Text);
    assert_edit_shows("text content", &mut ed, &|ed| {
        ed.apply(Command::PatchElement {
            index: 0,
            patch: ElementPatch::Text {
                text: "Something else entirely".into(),
            },
        })
        .expect("text");
    });
    assert_edit_shows("text invert", &mut ed, &|ed| {
        edit_props(ed, &|p| {
            if let ElementProps::Text { invert, .. } = p {
                *invert = true
            }
        })
    });
    assert_edit_shows("text align", &mut ed, &|ed| {
        edit_props(ed, &|p| {
            if let ElementProps::Text { align, .. } = p {
                *align = reyin_model::label::HAlign::Right
            }
        })
    });
}

#[test]
fn qr_content_error_correction_and_smallest_dot() {
    let mut ed = with_one(Kind::Qr);
    assert_edit_shows("qr content", &mut ed, &|ed| {
        ed.update_qr(
            0,
            crate::qr_payload("a completely different message"),
            None,
            None,
        )
        .expect("qr");
    });
    assert_edit_shows("qr error correction", &mut ed, &|ed| {
        ed.update_qr(0, None, Some(reyin_model::label::Ecc::H), None)
            .expect("qr");
    });
    assert_edit_shows("qr smallest dot", &mut ed, &|ed| {
        edit_props(ed, &|p| {
            if let ElementProps::Qr { min_module_um, .. } = p {
                *min_module_um = mm_to_um(1.0)
            }
        })
    });
}

#[test]
fn table_cells_borders_rows_and_columns() {
    let mut ed = Editor::new(crate::test_label_document(100_000, 150_000));
    while !ed.document().elements.is_empty() {
        ed.delete_element(0).expect("clear");
    }
    let table: LabelElement = serde_json::from_value(serde_json::json!({
        "type": "table", "id": "table",
        "frame": {"x": 2000, "y": 2000, "w": 60000, "h": 20000},
        "columns": [30000, 30000],
        "rows": [
            [{"text": "a"}, {"text": "b"}],
            [{"text": "c"}, {"text": "d"}]
        ],
        "borders": true
    }))
    .expect("table parses");
    ed.apply(Command::AddElement {
        element: table,
        index: 0,
    })
    .expect("add table");
    assert_edit_shows("table cell text", &mut ed, &|ed| {
        edit_props(ed, &|p| {
            if let ElementProps::Table { rows, .. } = p {
                rows[0][0].text = "changed".into()
            }
        })
    });
    assert_edit_shows("table borders", &mut ed, &|ed| {
        edit_props(ed, &|p| {
            if let ElementProps::Table { borders, .. } = p {
                *borders = false
            }
        })
    });
    assert_edit_shows("table rows", &mut ed, &|ed| {
        edit_props(ed, &|p| {
            if let ElementProps::Table { rows, columns, .. } = p {
                rows.push(vec![rows[0][0].clone(); columns.len()])
            }
        })
    });
}

/// An editor whose only element is the JSON element `value`.
fn with_json(value: serde_json::Value) -> Editor {
    let mut ed = Editor::new(crate::test_label_document(100_000, 150_000));
    while !ed.document().elements.is_empty() {
        ed.delete_element(0).expect("clear");
    }
    let element: LabelElement = serde_json::from_value(value).expect("element parses");
    ed.apply(Command::AddElement { element, index: 0 })
        .expect("add");
    ed
}

/// Render the Inspector with an explicit selection and return its rendered
/// mutations as text, so tests can assert which fields/notices it drew.
fn render_dump(
    ed: Editor,
    indices: Vec<usize>,
    warnings: Vec<reyin_render::LayoutWarning>,
) -> String {
    #[derive(Clone)]
    struct Start(
        std::rc::Rc<std::cell::RefCell<Option<Editor>>>,
        Vec<usize>,
        Vec<reyin_render::LayoutWarning>,
    );
    fn app() -> Element {
        let start = use_context::<Start>();
        let editor = use_signal(|| start.0.borrow_mut().take().expect("editor"));
        let indices = start.1.clone();
        let selected = use_signal(|| indices.first().copied());
        rsx! {
            crate::inspector::InspectorBody {
                editor,
                selected,
                indices,
                warnings: start.2.clone(),
            }
        }
    }
    let mut dom = VirtualDom::new(app).with_root_context(Start(
        std::rc::Rc::new(std::cell::RefCell::new(Some(ed))),
        indices,
        warnings,
    ));
    let edits = dom.rebuild_to_vec();
    assert!(!edits.edits.is_empty(), "the inspector draws its fields");
    format!("{:?}", edits.edits)
}

/// Mount the Inspector with an explicit selection: it must draw without panicking.
fn mounts_with(ed: Editor, indices: Vec<usize>) {
    let _ = render_dump(ed, indices, Vec::new());
}

/// Mount the inspector for the element at index 0 of `ed`.
fn mounts(ed: Editor) {
    mounts_with(ed, vec![0]);
}

#[test]
fn the_inspector_mounts_for_every_element_type() {
    for kind in [
        Kind::Text,
        Kind::Qr,
        Kind::Barcode,
        Kind::Rect,
        Kind::Ellipse,
        Kind::Line,
        Kind::Date,
        Kind::Counter,
    ] {
        mounts(with_one(kind));
    }
}

#[test]
fn a_vertical_or_horizontal_line_keeps_a_drawable_box() {
    assert_eq!(line_box(Um(0), Um(20_000)), (Um(1000), Um(20_000)));
    assert_eq!(line_box(Um(-30_000), Um(0)), (Um(30_000), Um(1000)));
}

#[test]
fn a_wider_barcode_widens_its_frame_instead_of_breaking_the_label() {
    let mut ed = with_one(Kind::Barcode);
    let before = ed.document().elements[0].common().frame.w;
    edit_props(&mut ed, &|p| {
        if let ElementProps::Barcode { symbology, .. } = p {
            *symbology = Symbology1d::Code39
        }
    });
    assert!(ed.document().elements[0].common().frame.w > before);
    assert!(draws(&ed, None).is_ok());
}

#[test]
fn an_edit_that_cannot_be_drawn_is_refused_and_undone() {
    // A bar width wider than the whole label.
    let mut ed = with_one(Kind::Barcode);
    let doc = ed.document().elements.clone();
    let msg = edit_props_msg(&mut ed, &|p| {
        if let ElementProps::Barcode { module_um, .. } = p {
            *module_um = mm_to_um(5.0)
        }
    });
    assert!(msg.is_some(), "the user is told why");
    assert_eq!(ed.document().elements, doc, "nothing changed");
    // A QR smallest dot too big for the label.
    let mut ed = with_one(Kind::Qr);
    let doc = ed.document().elements.clone();
    let msg = edit_props_msg(&mut ed, &|p| {
        if let ElementProps::Qr { min_module_um, .. } = p {
            *min_module_um = mm_to_um(5.0)
        }
    });
    assert!(msg.is_some());
    assert_eq!(ed.document().elements, doc);
    // A label that did not draw to begin with is left alone (its edits are not blamed).
    let mut ed = with_one(Kind::Rect);
    ed.apply(Command::PatchElement {
        index: 0,
        patch: ElementPatch::Frame {
            frame: reyin_model::geometry::Rect {
                x: Um(0),
                y: Um(0),
                w: Um(1),
                h: Um(1),
            },
        },
    })
    .ok();
    if draws(&ed, None).is_err() {
        assert_eq!(settle(&mut ed, 0, None, true, false), None);
    }
}

#[test]
fn bar_height_and_frame_height_agree_both_ways() {
    for hr in [
        HumanReadable::None,
        HumanReadable::Below,
        HumanReadable::Above,
    ] {
        for mm in [4.0, 10.0, 25.0] {
            let bar = mm_to_um(mm);
            let back = bars_for_frame_h(frame_h_for_bars(bar, hr), hr);
            assert!((back.0 - bar.0).abs() <= 2, "{hr:?} {mm}: {back:?}");
        }
    }
    // The picture really follows the bar height: taller bars draw taller.
    let mut ed = with_one(Kind::Barcode);
    let tall = |ed: &mut Editor, mm: f64| {
        let Some(LabelElement::Barcode(mut b)) = ed.document().elements.first().cloned() else {
            panic!("a barcode")
        };
        b.height_um = mm_to_um(mm);
        b.common.frame.h = frame_h_for_bars(b.height_um, b.human_readable);
        ed.apply(Command::UpdateElement {
            index: 0,
            element: LabelElement::Barcode(b),
        })
        .expect("update");
        picture(ed)
    };
    let (short, long) = (tall(&mut ed, 5.0), tall(&mut ed, 12.0));
    assert_ne!(short, long);
}

#[test]
fn editing_a_barcode_frame_height_sets_the_bar_height_and_never_panics_on_borrows() {
    let mut ed = with_one(Kind::Barcode);
    let el = ed.document().elements[0].clone();
    let old = el.common().frame;
    let mut frame = old;
    frame.h = mm_to_um(20.0);
    let updated = with_frame(&el, frame, old).expect("a barcode height edit is special");
    let LabelElement::Barcode(b) = &updated else {
        panic!("a barcode")
    };
    assert_eq!(b.common.frame.h, mm_to_um(20.0));
    assert_eq!(
        b.height_um,
        bars_for_frame_h(mm_to_um(20.0), b.human_readable)
    );
    // A width edit and other kinds are plain frame patches.
    let mut wide = old;
    wide.w = mm_to_um(40.0);
    assert!(with_frame(&el, wide, old).is_none());
    let rect = with_one(Kind::Rect).document().elements[0].clone();
    assert!(with_frame(&rect, frame, rect.common().frame).is_none());
    // The editor accepts the update as one step.
    ed.apply(Command::UpdateElement {
        index: 0,
        element: updated,
    })
    .expect("update");
    assert!(draws(&ed, None).is_ok());
}

#[test]
fn a_refused_edit_cannot_be_redone() {
    let mut ed = with_one(Kind::Barcode);
    let msg = edit_props_msg(&mut ed, &|p| {
        if let ElementProps::Barcode { module_um, .. } = p {
            *module_um = mm_to_um(5.0)
        }
    });
    assert!(msg.is_some());
    assert!(ed.redo().is_none());
}

#[test]
fn resizing_a_line_box_resizes_the_line_and_the_picture() {
    let mut ed = with_one(Kind::Line);
    assert_edit_shows("line box width", &mut ed, &|ed| {
        let el = ed.document().elements[0].clone();
        let old = el.common().frame;
        let mut f = old;
        f.w = mm_to_um(45.0);
        // What the canvas handles and the Width field do.
        ed.set_frame(0, f).expect("resize");
        let LabelElement::Line(l) = &ed.document().elements[0] else {
            panic!("a line")
        };
        assert_eq!(l.x2, f.w, "the line follows its box");
        assert!(
            with_frame(&el, f, old).is_some(),
            "the Width field takes the same path"
        );
    });
}
#[test]
fn the_inspector_mounts_for_table_group_and_image() {
    mounts(with_json(serde_json::json!({
        "type": "table", "id": "tb",
        "frame": {"x": 1000, "y": 1000, "w": 20000, "h": 8000},
        "columns": [10000, 10000],
        "rows": [[{"text": "a"}, {"text": "b"}]]
    })));
    mounts(with_json(serde_json::json!({
        "type": "group", "id": "g",
        "frame": {"x": 0, "y": 0, "w": 20000, "h": 20000},
        "children": [{
            "type": "text", "id": "gt", "text": "x",
            "frame": {"x": 0, "y": 0, "w": 10000, "h": 5000}
        }]
    })));
    mounts(with_json(serde_json::json!({
        "type": "image", "id": "img",
        "frame": {"x": 0, "y": 0, "w": 10000, "h": 10000},
        "source": "sha256:0000000000000000000000000000000000000000000000000000000000000000"
    })));
}

#[test]
fn every_palette_kind_has_element_properties() {
    for (kind, name, _) in palette::KINDS {
        let ed = with_one(kind);
        let element = &ed.document().elements[0];
        assert!(
            ElementProps::of(element).is_some(),
            "the {name} inspector has no ElementProps fields"
        );
    }
}

#[test]
fn group_and_image_are_arrange_only_with_a_reason() {
    let image = with_json(serde_json::json!({
        "type": "image", "id": "img",
        "frame": {"x": 0, "y": 0, "w": 10000, "h": 10000},
        "source": "sha256:0000000000000000000000000000000000000000000000000000000000000000"
    }));
    assert!(ElementProps::of(&image.document().elements[0]).is_none());
    let group = with_json(serde_json::json!({
        "type": "group", "id": "g",
        "frame": {"x": 0, "y": 0, "w": 20000, "h": 20000},
        "children": []
    }));
    assert!(ElementProps::of(&group.document().elements[0]).is_none());
}

#[test]
fn the_inspector_mounts_for_a_multi_selection() {
    let mut ed = with_one(Kind::Text);
    ed.duplicate(0).expect("duplicate");
    let a = ed.document().elements[0].common().frame;
    let b = ed.document().elements[1].common().frame;
    assert_ne!(a, b, "the two elements differ, so the fields are Mixed");
    mounts_with(ed, vec![0, 1]);
}

#[test]
fn an_empty_properties_selection_mounts_the_label_state() {
    mounts_with(
        Editor::new(crate::test_label_document(100_000, 150_000)),
        vec![],
    );
}

#[test]
fn the_empty_canvas_mounts_with_its_two_actions() {
    fn app() -> Element {
        let editor = use_signal(|| Editor::new(crate::test_label_document(62_000, 29_000)));
        let selected = use_signal(|| None::<usize>);
        let mut browsed = use_signal(|| false);
        rsx! { crate::inspector::empty::EmptyCanvas { editor, selected, on_browse: move |_| browsed.set(true) } }
    }
    let mut dom = VirtualDom::new(app);
    assert!(!dom.rebuild_to_vec().edits.is_empty());
}

#[test]
fn the_label_state_mounts() {
    fn app() -> Element {
        let editor = use_signal(|| Editor::new(crate::test_label_document(100_000, 150_000)));
        let selected = use_signal(|| None::<usize>);
        rsx! { crate::LabelSettings { editor, selected } }
    }
    let mut dom = VirtualDom::new(app);
    assert!(!dom.rebuild_to_vec().edits.is_empty());
}

fn table_editor() -> Editor {
    with_json(serde_json::json!({
        "type": "table", "id": "tb",
        "frame": {"x": 1000, "y": 1000, "w": 20000, "h": 8000},
        "columns": [10000, 10000],
        "rows": [[{"text": "a"}, {"text": "b"}]]
    }))
}

#[test]
fn the_field_matrix_is_complete_for_every_kind() {
    let cases: Vec<(&str, Editor, Vec<&str>)> = vec![
        (
            "text",
            with_one(Kind::Text),
            vec![
                "insp-x",
                "insp-y",
                "insp-w",
                "insp-h",
                "insp-rotation",
                "insp-text-content",
                "insp-text-font",
                "insp-text-align",
                "insp-text-valign",
                "insp-text-spacing",
                "insp-text-fit",
                "insp-text-invert",
                "insp-style-presets",
                "insp-arrange",
            ],
        ),
        (
            "qr",
            with_one(Kind::Qr),
            vec![
                "insp-x",
                "insp-y",
                "insp-qr-content",
                "insp-qr-ecc",
                "insp-qr-module",
                "insp-qr-version",
                "insp-arrange",
            ],
        ),
        (
            "barcode",
            with_one(Kind::Barcode),
            vec![
                "insp-barcode-data",
                "insp-barcode-symbology",
                "insp-barcode-module",
                "insp-barcode-height",
                "insp-barcode-readable",
                "insp-barcode-check",
                "insp-arrange",
            ],
        ),
        (
            "rectangle",
            with_one(Kind::Rect),
            vec![
                "insp-shape-stroke",
                "insp-shape-corner",
                "insp-shape-fill",
                "insp-arrange",
            ],
        ),
        (
            "ellipse",
            with_one(Kind::Ellipse),
            vec!["insp-shape-stroke", "insp-shape-fill", "insp-arrange"],
        ),
        (
            "line",
            with_one(Kind::Line),
            vec![
                "insp-line-thickness",
                "insp-line-length",
                "insp-line-angle",
                "insp-arrange",
            ],
        ),
        (
            "date",
            with_one(Kind::Date),
            vec![
                "insp-date-format",
                "insp-date-offset",
                "insp-date-timezone",
                "insp-style-font",
                "insp-style-size",
                "insp-style-align",
                "insp-style-bold",
            ],
        ),
        (
            "counter",
            with_one(Kind::Counter),
            vec![
                "insp-counter-name",
                "insp-counter-start",
                "insp-counter-step",
                "insp-counter-pad",
                "insp-counter-prefix",
                "insp-counter-suffix",
                "insp-style-font",
                "insp-style-size",
                "insp-style-bold",
            ],
        ),
        (
            "table",
            table_editor(),
            vec![
                "insp-table-rows",
                "insp-table-columns",
                "insp-table-borders",
                "insp-table-column-0",
                "insp-table-column-1",
                "insp-table-cell-font",
                "insp-table-cell-size",
                "insp-table-cell-align",
                "insp-table-cell-valign",
                "insp-table-cell-fit",
                "insp-table-cell-bold",
                "insp-table-cell-invert",
            ],
        ),
    ];
    for (name, ed, ids) in cases {
        let dump = render_dump(ed, vec![0], Vec::new());
        for id in ids {
            assert!(
                dump.contains(id),
                "{name}: the Inspector does not draw the {id} field"
            );
        }
    }
}

#[test]
fn a_locked_layer_is_read_only_with_an_unlock_notice() {
    let mut ed = with_one(Kind::Text);
    ed.apply(Command::PatchElement {
        index: 0,
        patch: ElementPatch::Locked { locked: true },
    })
    .expect("lock");
    let dump = render_dump(ed, vec![0], Vec::new());
    assert!(
        dump.contains("locked and read-only"),
        "the lock notice is shown"
    );
    assert!(
        dump.contains("Unlock selected"),
        "the Unlock action is reachable"
    );
    let locked_bools = dump.matches("Bool(true)").count();
    let unlocked_dump = render_dump(with_one(Kind::Text), vec![0], Vec::new());
    let unlocked_bools = unlocked_dump.matches("Bool(true)").count();
    assert!(
        locked_bools > unlocked_bools,
        "locked fields are disabled (locked bools {locked_bools} vs unlocked {unlocked_bools})"
    );

    // A mixed selection (one locked, one not) is disabled too and says how many.
    let mut ed = with_one(Kind::Text);
    ed.duplicate(0).expect("duplicate");
    ed.apply(Command::PatchElement {
        index: 0,
        patch: ElementPatch::Locked { locked: true },
    })
    .expect("lock");
    let dump = render_dump(ed, vec![0, 1], Vec::new());
    assert!(
        dump.contains("selected layers are locked"),
        "the mixed lock notice is shown"
    );
    assert!(
        dump.contains("Bool(true)"),
        "the mixed selection is read-only too"
    );
}

#[test]
fn a_hidden_layer_says_it_will_not_print() {
    let mut ed = with_one(Kind::Text);
    ed.apply(Command::PatchElement {
        index: 0,
        patch: ElementPatch::Hidden { hidden: true },
    })
    .expect("hide");
    let dump = render_dump(ed, vec![0], Vec::new());
    assert!(
        dump.contains("will not print"),
        "the hidden notice is shown"
    );
    assert!(dump.contains("Show selected"));
}

#[test]
fn mixed_frame_values_show_and_apply_to_all() {
    let mut ed = with_one(Kind::Text);
    ed.duplicate(0).expect("duplicate");
    // The duplicate is offset, so the X field is Mixed.
    assert_eq!(
        crate::inspector::layout::frame_value(
            &ed,
            &[0, 1],
            crate::inspector::selection::FrameField::X
        ),
        None
    );
    ed.set_frame(
        1,
        reyin_model::geometry::Rect {
            x: ed.document().elements[0].common().frame.x,
            ..ed.document().elements[1].common().frame
        },
    )
    .expect("same x");
    assert!(
        crate::inspector::layout::frame_value(
            &ed,
            &[0, 1],
            crate::inspector::selection::FrameField::X
        )
        .is_some()
    );
    let before = ed.document().elements.clone();
    crate::inspector::layout::apply_frame_value(
        &mut ed,
        &[0, 1],
        None,
        crate::inspector::selection::FrameField::X,
        5.0,
    )
    .expect("apply to all");
    for i in 0..2 {
        assert_eq!(
            ed.document().elements[i].common().frame.x,
            reyin_model::units::Um(5_000)
        );
    }
    ed.undo().expect("undo second");
    ed.undo().expect("undo first");
    assert_eq!(ed.document().elements, before);
}

#[test]
fn every_inspector_fold_id_is_registered() {
    let sources = [
        include_str!("inspector/mod.rs"),
        include_str!("inspector/label.rs"),
        include_str!("inspector/layout.rs"),
        include_str!("inspector/text.rs"),
        include_str!("inspector/qr.rs"),
        include_str!("inspector/barcode.rs"),
        include_str!("inspector/shape.rs"),
        include_str!("inspector/date_counter.rs"),
        include_str!("inspector/table.rs"),
        include_str!("inspector/style_presets.rs"),
    ];
    let mut missing = Vec::new();
    for source in sources {
        for part in source.split("Fold { id: \"insp-").skip(1) {
            let Some(id) = part.split('"').next() else {
                continue;
            };
            let full = format!("insp-{id}");
            if !crate::fold::FOLD_IDS.contains(&full.as_str()) {
                missing.push(full);
            }
        }
    }
    missing.sort();
    missing.dedup();
    assert!(
        missing.is_empty(),
        "folds missing from FOLD_IDS: {missing:?}"
    );
}

#[test]
fn qr_warnings_render_above_the_fields() {
    let mut ed = with_one(Kind::Qr);
    ed.duplicate(0).expect("duplicate");
    let id = ed.document().elements[0].common().id.clone();
    let warnings = vec![reyin_render::LayoutWarning::QrDense {
        element: id,
        module_dots: 2,
        module_um: Um(250),
    }];
    let dump = render_dump(ed, vec![0], warnings);
    let warning_at = dump.find("The dots of this QR code are small");
    let field_at = dump.find("insp-qr-content");
    assert!(warning_at.is_some(), "the warning text is drawn");
    assert!(field_at.is_some(), "the content field is drawn");
    assert!(
        warning_at.expect("warning") < field_at.expect("field"),
        "the warning block comes before the content field"
    );
}

#[test]
fn a_refused_text_edit_keeps_the_value_and_records_no_undo() {
    let mut ed = with_one(Kind::Date);
    let before = ed.document().elements.clone();
    let result = crate::props_panel::try_change_props_ed(&mut ed, 0, None, false, |p| {
        if let ElementProps::Date { format, .. } = p {
            *format = String::new();
        }
    });
    assert!(result.is_err(), "an empty date format is refused");
    assert_eq!(ed.document().elements, before, "the previous value stays");
    // The only undo step on the stack is the palette add from with_one; the
    // refused edit recorded nothing of its own.
    assert!(ed.undo().is_some());
    assert!(
        ed.document().elements.is_empty(),
        "undo removes the add, not a refused patch"
    );
}

#[test]
fn a_deleted_element_leaves_no_valid_published_selection() {
    let mut ed = with_one(Kind::Text);
    ed.duplicate(0).expect("duplicate");
    let selection = vec![0, 1];
    assert_eq!(crate::inspector::selection::valid(&ed, &selection).len(), 2);
    ed.delete_element(1).expect("delete");
    assert_eq!(crate::inspector::selection::valid(&ed, &selection), vec![0]);
    ed.delete_element(0).expect("delete");
    assert!(crate::inspector::selection::valid(&ed, &selection).is_empty());
}

#[test]
fn the_label_state_offers_make_continuous_for_a_fixed_length() {
    let ed = Editor::new(crate::test_label_document(100_000, 150_000));
    #[derive(Clone)]
    struct Start(std::rc::Rc<std::cell::RefCell<Option<Editor>>>);
    fn app() -> Element {
        let start = use_context::<Start>();
        let editor = use_signal(|| start.0.borrow_mut().take().expect("editor"));
        let selected = use_signal(|| None::<usize>);
        rsx! { crate::LabelSettings { editor, selected } }
    }
    let mut dom = VirtualDom::new(app)
        .with_root_context(Start(std::rc::Rc::new(std::cell::RefCell::new(Some(ed)))));
    dom.rebuild_in_place();
    let html = dioxus_ssr::render(&dom);
    assert!(
        html.contains("label-stock-kind") && html.contains("Continuous roll"),
        "a fixed-length label offers the continuous roll choice: {html}"
    );
    assert!(
        html.contains("label-length") && !html.contains("label-length-auto"),
        "a fixed-length label has a length box: {html}"
    );
}

#[test]
fn the_label_section_has_the_name_and_the_unsaved_state() {
    let ed = Editor::new(crate::test_label_document(100_000, 150_000));
    #[derive(Clone)]
    struct Start(std::rc::Rc<std::cell::RefCell<Option<Editor>>>);
    fn app() -> Element {
        let start = use_context::<Start>();
        let editor = use_signal(|| start.0.borrow_mut().take().expect("editor"));
        let selected = use_signal(|| None::<usize>);
        rsx! { crate::LabelSettings { editor, selected } }
    }
    let mut dom = VirtualDom::new(app)
        .with_root_context(Start(std::rc::Rc::new(std::cell::RefCell::new(Some(ed)))));
    dom.rebuild_in_place();
    let text = dioxus_ssr::render(&dom);
    assert!(text.contains("insp-label-name"), "an editable Name field");
    assert!(
        text.contains("Unsaved changes") || text.contains("Saved"),
        "the saved state sits next to the name"
    );
}

#[test]
fn arrow_step_replaces_a_stale_typed_value() {
    install_test_converter();
    let (mut dom, id) = number_field_dom();
    // Typing alone changes nothing in the label until blur or Enter.
    dom.runtime().handle_event("input", form_event("7.5"), id);
    dom.process_events();
    let edits = dom.render_immediate_to_vec();
    assert_eq!(attribute(&edits, id, "value").as_deref(), Some("7.5"));
    assert!(!format!("{:?}", edits.edits).contains("calls=1"));
    // ArrowUp steps the model and replaces the typed text.
    dom.runtime()
        .handle_event("keydown", key_event(Key::ArrowUp), id);
    dom.process_events();
    let edits = dom.render_immediate_to_vec();
    assert_eq!(
        attribute(&edits, id, "value").as_deref(),
        Some("8"),
        "the rendered input shows the value stepped from the typed text"
    );
}

#[test]
fn a_number_field_applies_on_blur_and_on_enter_once_each() {
    install_test_converter();
    // Blur applies the typed value, once.
    let (mut dom, id) = number_field_dom();
    dom.runtime().handle_event("input", form_event("9"), id);
    dom.process_events();
    assert!(
        !format!("{:?}", dom.render_immediate_to_vec().edits).contains("calls=1"),
        "typing alone applies nothing"
    );
    dom.runtime().handle_event("blur", focus_event(), id);
    dom.process_events();
    let text = format!("{:?}", dom.render_immediate_to_vec().edits);
    assert!(text.contains("value=9 calls=1"), "{text}");
    // Enter applies, and the blur that follows finds nothing left to apply.
    let (mut dom, id) = number_field_dom();
    dom.runtime().handle_event("input", form_event("9"), id);
    dom.process_events();
    dom.runtime()
        .handle_event("keydown", key_event(Key::Enter), id);
    dom.process_events();
    let text = format!("{:?}", dom.render_immediate_to_vec().edits);
    assert!(text.contains("value=9 calls=1"), "{text}");
    dom.runtime().handle_event("blur", focus_event(), id);
    dom.process_events();
    let after = format!("{:?}", dom.render_immediate_to_vec().edits);
    assert!(!after.contains("calls=2"), "{after}");
    // A refused value under the field: nothing applies.
    let (mut dom, id) = number_field_dom();
    dom.runtime().handle_event("input", form_event("900"), id);
    dom.process_events();
    dom.runtime()
        .handle_event("keydown", key_event(Key::Enter), id);
    dom.process_events();
    let text = format!("{:?}", dom.render_immediate_to_vec().edits);
    assert!(text.contains("Not applied: must be between"), "{text}");
    assert!(!text.contains("calls=1"), "{text}");
}

#[test]
fn cancelling_a_mixed_number_leaves_the_field_mixed_without_a_blur_error() {
    install_test_converter();
    fn unexpected_value(_: f64) {
        panic!("a cancelled edit must not apply");
    }
    fn app() -> Element {
        rsx! {
            crate::inspector::fields::NumberField {
                id: "mixed-number",
                label: "X",
                value: None,
                step: 0.5,
                min: -100.0,
                max: 100.0,
                on_value: unexpected_value,
            }
        }
    }
    let mut dom = VirtualDom::new(app);
    let id = element_id(&dom.rebuild_to_vec(), "mixed-number");
    dom.runtime().handle_event("focus", focus_event(), id);
    dom.process_events();
    dom.runtime().handle_event("input", form_event("7.5"), id);
    dom.process_events();
    dom.render_immediate_to_vec();

    dom.runtime()
        .handle_event("keydown", key_event(Key::Escape), id);
    dom.process_events();
    let edits = dom.render_immediate_to_vec();
    assert_eq!(attribute(&edits, id, "value").as_deref(), Some(""));

    dom.runtime().handle_event("blur", focus_event(), id);
    dom.process_events();
    let edits = format!("{:?}", dom.render_immediate_to_vec().edits);
    assert!(!edits.contains("Not applied"), "{edits}");
}

#[test]
fn inspector_text_and_number_keys_leave_composition_to_the_input_method() {
    install_test_converter();
    let (mut dom, number) = number_field_dom();
    dom.runtime().handle_event("focus", focus_event(), number);
    dom.process_events();
    dom.runtime()
        .handle_event("input", form_event("7.5"), number);
    dom.process_events();
    dom.render_immediate_to_vec();
    for key in [Key::ArrowUp, Key::Enter, Key::Escape] {
        dom.runtime()
            .handle_event("keydown", key_event_with_composition(key, true), number);
        dom.process_events();
        let edits = format!("{:?}", dom.render_immediate_to_vec().edits);
        assert!(!edits.contains("calls=1"), "{edits}");
    }
    dom.runtime()
        .handle_event("keydown", key_event(Key::Enter), number);
    dom.process_events();
    let edits = format!("{:?}", dom.render_immediate_to_vec().edits);
    assert!(edits.contains("value=7.5 calls=1"), "{edits}");

    let (mut dom, value, text) = value_and_text_dom();
    for (id, outcome) in [(value, "vcalls=1"), (text, "tcalls=1")] {
        dom.runtime().handle_event("focus", focus_event(), id);
        dom.process_events();
        dom.runtime().handle_event("input", form_event("b"), id);
        dom.process_events();
        dom.render_immediate_to_vec();
        for key in [Key::Escape, Key::Enter] {
            dom.runtime()
                .handle_event("keydown", key_event_with_composition(key, true), id);
            dom.process_events();
            let edits = format!("{:?}", dom.render_immediate_to_vec().edits);
            assert!(!edits.contains(outcome), "{edits}");
        }
        // On a phone Return adds a line to the text area instead of applying it (MO-5L).
        if outcome == "tcalls=1" && !crate::inspector::fields::ENTER_APPLIES {
            continue;
        }
        dom.runtime()
            .handle_event("keydown", key_event(Key::Enter), id);
        dom.process_events();
        let edits = format!("{:?}", dom.render_immediate_to_vec().edits);
        assert!(edits.contains(outcome), "{edits}");
    }
}

#[test]
fn a_refused_value_field_shows_the_error_then_resyncs_on_blur() {
    install_test_converter();
    fn app() -> Element {
        rsx! {
            crate::inspector::fields::ValueField {
                id: "vf-test",
                label: "Value",
                value: "7.1".to_string(),
                on_commit: move |_| Err("value refused".to_string()),
            }
        }
    }
    let mut dom = VirtualDom::new(app);
    let edits = dom.rebuild_to_vec();
    let id = element_id(&edits, "vf-test");
    dom.runtime().handle_event("input", form_event("bad"), id);
    dom.process_events();
    dom.runtime()
        .handle_event("keydown", key_event(Key::Enter), id);
    dom.process_events();
    let edits = dom.render_immediate_to_vec();
    assert!(
        format!("{:?}", edits.edits).contains("value refused"),
        "the refusal is shown inline"
    );
    // Leaving the box shows the label's value again; the refusal stays until
    // the next edit, so the person can read why nothing changed.
    dom.runtime().handle_event("blur", focus_event(), id);
    dom.process_events();
    let edits = dom.render_immediate_to_vec();
    assert_eq!(attribute(&edits, id, "value").as_deref(), Some("7.1"));
    dom.runtime().handle_event("focus", focus_event(), id);
    dom.process_events();
    let text = format!("{:?}", dom.render_immediate_to_vec().edits);
    assert!(
        !text.contains("value refused"),
        "focusing clears it: {text}"
    );
}

#[test]
fn text_and_qr_content_apply_without_an_apply_button() {
    for kind in [Kind::Text, Kind::Qr] {
        let dump = render_dump(with_one(kind), vec![0], Vec::new());
        assert!(!dump.contains("Apply text"), "{kind:?}");
        assert!(!dump.contains("Apply content"), "{kind:?}");
        assert!(
            dump.contains("Changes apply when you leave a field or press Enter"),
            "the rule is stated once: {kind:?}"
        );
        assert_eq!(
            dump.matches("Changes apply when you leave a field").count(),
            1,
            "{kind:?}"
        );
    }
}

/// A ValueField and a TextAreaField that count how often they apply.
fn value_and_text_dom() -> (VirtualDom, ElementId, ElementId) {
    fn app() -> Element {
        let mut value_calls = use_signal(|| 0u32);
        let mut text_calls = use_signal(|| 0u32);
        rsx! {
            crate::inspector::fields::ValueField {
                id: "vf-count",
                label: "Value",
                value: "a".to_string(),
                on_commit: move |_| {
                    value_calls += 1;
                    Ok(())
                },
            }
            crate::inspector::fields::TextAreaField {
                id: "ta-count",
                label: "Text",
                value: "a".to_string(),
                on_apply: move |_| {
                    text_calls += 1;
                    Ok(())
                },
            }
            div { id: "out", "vcalls={value_calls()} tcalls={text_calls()}" }
        }
    }
    let mut dom = VirtualDom::new(app);
    let edits = dom.rebuild_to_vec();
    let v = element_id(&edits, "vf-count");
    let t = element_id(&edits, "ta-count");
    (dom, v, t)
}

#[test]
fn text_fields_apply_on_enter_and_blur_exactly_once() {
    install_test_converter();
    let (mut dom, v, t) = value_and_text_dom();
    // Single line: Enter applies, the blur after it does not apply again.
    dom.runtime().handle_event("input", form_event("b"), v);
    dom.process_events();
    dom.runtime()
        .handle_event("keydown", key_event(Key::Enter), v);
    dom.process_events();
    dom.runtime().handle_event("blur", focus_event(), v);
    dom.process_events();
    let text = format!("{:?}", dom.render_immediate_to_vec().edits);
    assert!(text.contains("vcalls=1"), "{text}");
    // Text area: Enter applies; typing alone does not; blur applies once.
    dom.runtime().handle_event("input", form_event("b"), t);
    dom.process_events();
    assert!(!format!("{:?}", dom.render_immediate_to_vec().edits).contains("tcalls=1"));
    dom.runtime()
        .handle_event("keydown", key_event(Key::Enter), t);
    dom.process_events();
    dom.runtime().handle_event("blur", focus_event(), t);
    dom.process_events();
    let text = format!("{:?}", dom.render_immediate_to_vec().edits);
    assert!(text.contains("tcalls=1"), "{text}");
}

#[test]
fn a_text_area_applies_on_blur_alone() {
    install_test_converter();
    let (mut dom, _v, t) = value_and_text_dom();
    dom.runtime().handle_event("input", form_event("c"), t);
    dom.process_events();
    dom.runtime().handle_event("blur", focus_event(), t);
    dom.process_events();
    let text = format!("{:?}", dom.render_immediate_to_vec().edits);
    assert!(text.contains("tcalls=1"), "{text}");
}

// --- P-17: the redesigned Inspector ---------------------------------------------

/// Serialises the tests that read or change the global fold state.
#[cfg(not(feature = "desktop"))]
static FOLD_STATE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Where `needle` first appears in the render, or a panic naming it.
fn at(dump: &str, needle: &str) -> usize {
    dump.find(needle)
        .unwrap_or_else(|| panic!("the Inspector does not draw {needle}"))
}

/// The needles must appear in `source` in this order. The render stream does not
/// follow document order, so the order of the sections is checked in the source
/// that draws them (the same way the fold-id registry test reads it).
fn assert_source_order(what: &str, source: &str, needles: &[&str]) {
    let mut last = 0usize;
    for needle in needles {
        let at = source[last..]
            .find(needle)
            .unwrap_or_else(|| panic!("{what}: `{needle}` is missing or out of order"))
            + last;
        last = at + needle.len();
    }
}

#[test]
fn the_first_section_is_the_purpose_block_and_the_bottom_is_shared() {
    // The Inspector body: title menu, kind panel, then Position and size, then Arrange.
    assert_source_order(
        "the body",
        include_str!("inspector/mod.rs"),
        &[
            "title_menu::TitleMenu",
            "layout::AlignGroup",
            "text::TextSettings",
            "qr::QrSettings",
            "barcode::BarcodeSettings",
            "shape::ShapeSettings",
            "date_counter::DateSettings",
            "table::TableSettings",
            "layout::PositionAndSize",
            "layout::Arrange",
        ],
    );
    // The first block of every kind is its purpose, never position or arrange.
    for (name, source) in [
        ("text", include_str!("inspector/text.rs")),
        ("qr", include_str!("inspector/qr.rs")),
        ("barcode", include_str!("inspector/barcode.rs")),
        ("shape", include_str!("inspector/shape.rs")),
        (
            "date and counter",
            include_str!("inspector/date_counter.rs"),
        ),
        ("table", include_str!("inspector/table.rs")),
    ] {
        let first_fold = source
            .split("Fold { id: \"")
            .nth(1)
            .expect("has a fold")
            .split('"')
            .next()
            .expect("an id");
        assert!(
            !first_fold.contains("position") && !first_fold.contains("arrange"),
            "{name}: starts with {first_fold}"
        );
    }
    // And every panel mounts with Position and size and Arrange drawn.
    for (name, ed) in [
        ("text", with_one(Kind::Text)),
        ("qr", with_one(Kind::Qr)),
        ("barcode", with_one(Kind::Barcode)),
        ("rect", with_one(Kind::Rect)),
        ("line", with_one(Kind::Line)),
        ("date", with_one(Kind::Date)),
        ("counter", with_one(Kind::Counter)),
        ("table", table_editor()),
    ] {
        let dump = render_dump(ed, vec![0], Vec::new());
        assert!(
            dump.contains("insp-position-size-body"),
            "{name}: Position and size"
        );
        assert!(dump.contains("insp-arrange-body"), "{name}: Arrange");
    }
}

#[test]
fn the_panels_follow_the_designed_order() {
    assert_source_order(
        "text",
        include_str!("inspector/text.rs"),
        &[
            "id: \"insp-text\"",
            "insp-text-content",
            "insp-text-variable",
            "id: \"insp-text-style\"",
            "insp-text-font",
            "id: \"insp-text-fit-block\"",
            "insp-text-fit",
            "insp-text-invert",
        ],
    );
    assert_source_order(
        "qr",
        include_str!("inspector/qr.rs"),
        &[
            "id: \"insp-qr\"",
            "insp-qr-content",
            "id: \"insp-qr-settings\"",
            "SmallestDotField {",
            "insp-qr-version",
            "id: \"insp-qr-ecc-block\"",
            "id: \"insp-qr-ecc\"",
            "id: \"insp-qr-check\"",
        ],
    );
    assert_source_order(
        "barcode",
        include_str!("inspector/barcode.rs"),
        &[
            "insp-barcode-data",
            "insp-barcode-symbology",
            "insp-barcode-check",
            "id: \"insp-barcode-settings\"",
            "insp-barcode-module",
            "insp-barcode-height",
            "insp-barcode-readable",
            "insp-barcode-fit",
        ],
    );
    assert_source_order(
        "date and counter",
        include_str!("inspector/date_counter.rs"),
        &[
            "insp-date-format",
            "insp-date-example",
            "insp-date-offset",
            "insp-date-timezone",
            "id: \"insp-date-style\"",
            "insp-counter-start",
            "insp-counter-prefix",
            "insp-counter-example",
            "insp-counter-name",
            "id: \"insp-counter-style\"",
        ],
    );
    assert_source_order(
        "table",
        include_str!("inspector/table.rs"),
        &[
            "id: \"insp-table\"",
            "insp-table-add-row",
            "insp-table-cell-font",
            "id: \"insp-table-look\"",
            "insp-table-rows",
            "insp-table-borders",
            "insp-table-column-",
        ],
    );
    assert_source_order(
        "label",
        include_str!("lib.rs")
            .split_once("pub(crate) fn LabelSettings(")
            .expect("label properties")
            .1,
        &[
            "insp-label-name",
            "label-stock-kind",
            "label-width",
            "label-size-presets",
            "label-dpi",
        ],
    );
}

#[test]
fn the_qr_panel_shows_the_dot_count_beside_the_dot_size() {
    let dump = render_dump(with_one(Kind::Qr), vec![0], Vec::new());
    assert!(
        dump.contains("printer dot"),
        "the printer dot count is shown"
    );
    assert!(dump.contains("insp-qr-module") && dump.contains("insp-qr-version"));
    assert!(
        dump.contains("insp-qr-ecc"),
        "the segmented error correction is drawn"
    );
}

#[test]
fn a_fine_qr_code_has_no_warning_box() {
    let dump = render_dump(with_one(Kind::Qr), vec![0], Vec::new());
    assert!(
        !dump.contains("instead of")
            && !dump.contains("weakest")
            && !dump.contains("insp-warnings"),
        "no warning box when there is nothing to warn about"
    );
    assert!(
        dump.contains("meets the minimum"),
        "the passing check is a tick beside the field"
    );
}

#[test]
fn a_real_qr_problem_is_still_shown() {
    let ed = with_one(Kind::Qr);
    let id = ed.document().elements[0].common().id.clone();
    let warnings = vec![reyin_render::LayoutWarning::QrLowErrorCorrection {
        element: id,
        used: reyin_qr::Ecc::L,
        requested: reyin_qr::Ecc::M,
    }];
    let dump = render_dump(ed, vec![0], warnings);
    assert!(
        dump.contains("instead of M"),
        "a real problem is still said"
    );
}

#[test]
fn the_title_menu_is_drawn_for_one_or_several_elements() {
    let dump = render_dump(with_one(Kind::Text), vec![0], Vec::new());
    assert!(dump.contains("insp-title-menu-button"));
    let mut ed = with_one(Kind::Text);
    ed.duplicate(0).expect("duplicate");
    let dump = render_dump(ed, vec![0, 1], Vec::new());
    assert!(dump.contains("insp-title-menu-button"));
    assert!(
        dump.contains("insp-align-body"),
        "several elements get Align"
    );
    assert!(dump.contains("insp-distribute-body"));
}

#[test]
fn the_title_menu_lock_hide_duplicate_and_delete_work() {
    use crate::inspector::title_menu::{TitleAction, row_action, rows, run};
    use crate::ui::menu::MenuRow;
    let mut ed = with_one(Kind::Text);
    // Lock, then unlock.
    assert_eq!(run(&mut ed, &[0], TitleAction::ToggleLock), Ok(None));
    assert!(ed.document().elements[0].common().locked);
    assert_eq!(run(&mut ed, &[0], TitleAction::ToggleLock), Ok(None));
    assert!(!ed.document().elements[0].common().locked);
    // Hide, then show.
    assert_eq!(run(&mut ed, &[0], TitleAction::ToggleHide), Ok(None));
    assert!(ed.document().elements[0].common().hidden);
    assert_eq!(run(&mut ed, &[0], TitleAction::ToggleHide), Ok(None));
    assert!(!ed.document().elements[0].common().hidden);
    // Duplicate selects the copy and is one undo step.
    let before = ed.document().elements.len();
    assert_eq!(
        run(&mut ed, &[0], TitleAction::Duplicate),
        Ok(Some(Some(1)))
    );
    assert_eq!(ed.document().elements.len(), before + 1);
    ed.undo().expect("undo");
    assert_eq!(ed.document().elements.len(), before);
    // Several elements cannot be duplicated at once.
    ed.duplicate(0).expect("copy");
    assert!(run(&mut ed, &[0, 1], TitleAction::Duplicate).is_err());
    // Delete clears the selection and undoes.
    let n = ed.document().elements.len();
    assert_eq!(run(&mut ed, &[1], TitleAction::Delete), Ok(Some(None)));
    assert_eq!(ed.document().elements.len(), n - 1);
    ed.undo().expect("undo");
    assert_eq!(ed.document().elements.len(), n);
    // A locked element cannot be hidden, duplicated or deleted, and the menu says why.
    assert_eq!(run(&mut ed, &[0], TitleAction::ToggleLock), Ok(None));
    assert!(run(&mut ed, &[0], TitleAction::ToggleHide).is_err());
    let n_locked = ed.document().elements.len();
    assert!(run(&mut ed, &[0], TitleAction::Duplicate).is_err());
    assert!(run(&mut ed, &[0], TitleAction::Delete).is_err());
    assert_eq!(ed.document().elements.len(), n_locked, "nothing changed");
    let menu = rows(true, true, false, 1);
    let blocked = menu
        .iter()
        .filter(|r| matches!(r, MenuRow::Entry(e) if e.disabled && !e.reason.is_empty()))
        .count();
    assert_eq!(
        blocked, 3,
        "Hide, Duplicate and Delete are blocked with a reason"
    );
    // Every entry row maps to an action; the separator does not.
    for (i, row) in menu.iter().enumerate() {
        assert_eq!(matches!(row, MenuRow::Entry(_)), row_action(i).is_some());
    }
}

#[test]
fn arrange_has_rotation_and_order_and_the_old_actions_are_in_the_menu() {
    let dump = render_dump(with_one(Kind::Text), vec![0], Vec::new());
    let arrange = at(&dump, "insp-arrange-body");
    assert!(dump.contains("insp-rotation"), "Rotation is in Arrange");
    assert_source_order(
        "layout",
        include_str!("inspector/layout.rs"),
        &[
            "fn PositionAndSize",
            "insp-position-size",
            "fn Arrange",
            "insp-rotation",
        ],
    );
    assert!(arrange > 0);
    // The old Arrange rows are gone from the panel body and live in the menu.
    assert!(!dump.contains("Delete selected"));
}

/// The new fields the P-17 panels add (the old ones are in the field matrix).
/// Static ids are not in the render stream, so these check what is dynamic: the
/// live example text, and the table actions through the functions they call.
#[test]
fn the_new_fields_are_reachable() {
    // A pinned clock keeps the example deterministic: a new Date element shows
    // the injected today, never the old 1 Jan 2024 sample.
    let ed = with_one(Kind::Date);
    let today = crate::inspector::date_counter::resolved_example(&ed, 0, None).expect("resolves");
    assert_eq!(today, "04/03/2026", "the example uses the injected today");
    let dump = render_dump(ed, vec![0], Vec::new());
    assert!(
        dump.contains(&today) && !dump.contains("2024"),
        "the date example is the injected today: {dump}"
    );
    let dump = render_dump(with_one(Kind::Counter), vec![0], Vec::new());
    let ed = with_one(Kind::Counter);
    let first = crate::inspector::date_counter::resolved_example(&ed, 0, None).expect("resolves");
    assert!(dump.contains(&first), "the counter example is drawn");
    let dump = render_dump(with_one(Kind::Barcode), vec![0], Vec::new());
    assert!(dump.contains("Fits:"), "the barcode fit tick is drawn");
    // The table actions.
    use crate::inspector::table::{add_column, add_row, remove_column, remove_row};
    let ed = table_editor();
    let LabelElement::Table(t) = &ed.document().elements[0] else {
        panic!("table")
    };
    let (mut columns, mut rows) = (t.columns.clone(), t.rows.clone());
    add_row(&columns, &mut rows, 0);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1].len(), columns.len());
    add_column(&mut columns, &mut rows, 0);
    assert_eq!((columns.len(), rows[0].len(), rows[1].len()), (3, 3, 3));
    assert_eq!(
        columns[1], columns[0],
        "a new column is as wide as its neighbour"
    );
    remove_column(&mut columns, &mut rows, 1);
    remove_row(&mut rows, 1);
    assert_eq!((columns.len(), rows.len(), rows[0].len()), (2, 1, 2));
    remove_row(&mut rows, 0);
    remove_column(&mut columns, &mut rows, 0);
    remove_column(&mut columns, &mut rows, 0);
    assert_eq!(
        (columns.len(), rows.len()),
        (1, 1),
        "the last row and column stay"
    );
}

#[test]
fn the_label_panel_draws_its_three_blocks() {
    fn app() -> Element {
        let editor = use_signal(|| Editor::new(crate::test_label_document(40_000, 30_000)));
        let selected = use_signal(|| None::<usize>);
        rsx! { crate::LabelSettings { editor, selected } }
    }
    let mut dom = VirtualDom::new(app);
    dom.rebuild_in_place();
    let dump = dioxus_ssr::render(&dom);
    for id in [
        "insp-label-name",
        "label-stock-kind",
        "label-width",
        "label-size-presets",
        "label-dpi",
    ] {
        assert!(dump.contains(id), "{id} is drawn");
    }
    // Variables have their own panel: Label properties does not repeat them.
    assert!(!dump.contains("label-variables"), "{dump}");
}

#[test]
fn size_presets_round_trip() {
    use crate::inspector::label::{size_key, size_presets};
    for continuous in [false, true] {
        let presets = size_presets(continuous);
        assert!(!presets.is_empty());
        for (key, text, width, length) in presets {
            assert_eq!(length.is_none(), continuous, "{key}");
            assert_eq!(size_key(width, length), key);
            assert!(!text.is_empty());
        }
    }
    assert_eq!(size_key(41.0, Some(30.0)), "custom");
}

/// A continuous roll has no length box: it says the length is automatic, and the
/// one-click sizes are roll widths.
#[test]
fn a_continuous_label_shows_an_automatic_length() {
    fn app() -> Element {
        let editor = use_signal(|| {
            let fixed = Editor::new(crate::test_label_document(62_000, 30_000));
            crate::inspector::label::label_size_edit(&fixed, 62.0, None).expect("continuous")
        });
        let selected = use_signal(|| None::<usize>);
        rsx! { crate::LabelSettings { editor, selected } }
    }
    let mut dom = VirtualDom::new(app);
    dom.rebuild_in_place();
    let html = dioxus_ssr::render(&dom);
    assert!(
        html.contains("label-length-auto") && html.contains("Automatic"),
        "{html}"
    );
    // The calibration tip is for separate labels only.
    assert!(!html.contains("label-stock-help"), "{html}");
    assert!(
        html.contains("62 mm") && !html.contains("40 × 30"),
        "{html}"
    );
}

#[test]
fn the_date_and_counter_examples_are_live() {
    use crate::inspector::date_counter::{counter_examples, resolved_example};
    let ed = with_one(Kind::Date);
    let text = resolved_example(&ed, 0, None).expect("resolves");
    assert!(!text.is_empty());
    assert_eq!(
        counter_examples(1, 1, 6, "SEQ-", "", 3),
        vec!["SEQ-000001", "SEQ-000002", "SEQ-000003"]
    );
    assert_eq!(counter_examples(-1, 2, 3, "", "!", 2), vec!["-01!", "001!"]);
    // The example follows the engine's own padding.
    let ed = with_one(Kind::Counter);
    let reyin_model::label::Element::Counter(c) = &ed.document().elements[0] else {
        panic!("counter")
    };
    let first = resolved_example(&ed, 0, None).expect("resolves");
    assert_eq!(
        counter_examples(c.start, c.step, c.pad, &c.prefix, &c.suffix, 1)[0],
        first
    );
}

#[test]
fn qr_helpers_pick_content_types_and_dot_counts() {
    use crate::inspector::qr::{ContentType, content_type, dots_text, gauge_percent, payload_as};
    let link = payload_as("reyin.example", ContentType::Link).expect("link");
    assert_eq!(link["url"], "https://reyin.example");
    assert_eq!(content_type(&link), Some(ContentType::Link));
    let text = payload_as("hi", ContentType::Text).expect("text");
    assert_eq!(content_type(&text), Some(ContentType::Text));
    assert!(payload_as("  ", ContentType::Text).is_none());
    assert_eq!(dots_text(500, 203), "4 printer dots");
    // A printer draws whole dots: 0.40 mm at 203 dpi rounds up to 4 dots, 0.50 mm.
    assert_eq!(
        dots_text(400, 203),
        "4 printer dots, prints as 0.50 mm at 203 dpi"
    );
    assert_eq!(
        dots_text(400, 300),
        "5 printer dots, prints as 0.42 mm at 300 dpi"
    );
    // The fit never draws fewer than three dots per module.
    assert_eq!(
        dots_text(125, 203),
        "3 printer dots, prints as 0.38 mm at 203 dpi"
    );
    assert_eq!(gauge_percent(400), 50.0);
    assert_eq!(gauge_percent(5_000), 100.0);
}

/// Type `typed` into the field `field_id` of the Inspector for element 0 and leave
/// the field; returns the elements afterwards and whether ONE Undo restores the
/// elements from before the edit.
fn type_and_blur(ed: Editor, field_id: &str, typed: &str) -> (Vec<LabelElement>, bool) {
    install_test_converter();
    type Out = std::rc::Rc<std::cell::RefCell<Option<Signal<Editor>>>>;
    #[derive(Clone)]
    struct Start(std::rc::Rc<std::cell::RefCell<Option<Editor>>>, Out);
    fn app() -> Element {
        let start = use_context::<Start>();
        let editor = use_signal(|| start.0.borrow_mut().take().expect("editor"));
        *start.1.borrow_mut() = Some(editor);
        let selected = use_signal(|| Some(0usize));
        rsx! {
            crate::inspector::InspectorBody { editor, selected, indices: vec![0], warnings: Vec::new() }
        }
    }
    let out: Out = Out::default();
    let mut dom = VirtualDom::new(app).with_root_context(Start(
        std::rc::Rc::new(std::cell::RefCell::new(Some(ed))),
        out.clone(),
    ));
    let edits = dom.rebuild_to_vec();
    let id = element_id(&edits, field_id);
    let read = |dom: &VirtualDom| {
        dom.in_runtime(|| {
            let editor = out.borrow().expect("editor");
            editor.read().document().elements.clone()
        })
    };
    let before = read(&dom);
    dom.runtime().handle_event("input", form_event(typed), id);
    dom.process_events();
    dom.runtime().handle_event("blur", focus_event(), id);
    dom.process_events();
    let after = read(&dom);
    let one_undo = dom.in_runtime(|| {
        let mut editor = out.borrow().expect("editor");
        editor.write().undo();
        let restored = editor.read().document().elements.clone();
        restored == before
    });
    (after, one_undo)
}

#[test]
fn every_kind_applies_a_typed_value_on_blur_as_one_undo_step() {
    use reyin_model::label::Element as E;
    // Text content (a text area).
    let (els, steps) = type_and_blur(with_one(Kind::Text), "insp-text-content", "Fresh words");
    assert!(matches!(&els[0], E::Text(t) if t.text == "Fresh words"));
    assert!(steps, "text content is one undo step");
    // QR content (a text area).
    let (els, steps) = type_and_blur(with_one(Kind::Qr), "insp-qr-content", "https://x.example/1");
    assert!(
        matches!(&els[0], E::Qr(q) if crate::inspector::qr::qr_content(&q.payload).as_deref() == Some("https://x.example/1"))
    );
    assert!(steps, "QR content and size are one undo step");
    // Barcode data (a value field).
    let (els, steps) = type_and_blur(with_one(Kind::Barcode), "insp-barcode-data", "12345670");
    assert!(matches!(&els[0], E::Barcode(b) if b.data == "12345670"));
    assert!(steps);
    // Date format.
    let (els, steps) = type_and_blur(with_one(Kind::Date), "insp-date-format", "yyyy-MM-dd");
    assert!(matches!(&els[0], E::Date(d) if d.format == "yyyy-MM-dd"));
    assert!(steps);
    // Counter prefix.
    let (els, steps) = type_and_blur(with_one(Kind::Counter), "insp-counter-prefix", "N-");
    assert!(matches!(&els[0], E::Counter(c) if c.prefix == "N-"));
    assert!(steps);
    // Shape stroke (a number field).
    let (els, steps) = type_and_blur(with_one(Kind::Rect), "insp-shape-stroke", "1.2");
    assert!(matches!(&els[0], E::Rect(r) if r.stroke_um == Um(1200)));
    assert!(steps);
    // Line length.
    let (els, steps) = type_and_blur(with_one(Kind::Line), "insp-line-thickness", "0.8");
    assert!(matches!(&els[0], E::Line(l) if l.thickness_um == Um(800)));
    assert!(steps);
    // Table column width.
    let (els, steps) = type_and_blur(table_editor(), "insp-table-column-0", "12");
    assert!(matches!(&els[0], E::Table(t) if t.columns[0] == Um(12_000)));
    assert!(steps);
    // Position (every kind): the hidden-by-default block still applies edits.
    let (els, steps) = type_and_blur(with_one(Kind::Text), "insp-x", "7");
    assert_eq!(els[0].common().frame.x, Um(7_000));
    assert!(steps);
}

#[cfg(not(feature = "desktop"))]
#[test]
fn position_and_size_start_collapsed_and_the_choice_is_remembered() {
    let _guard = FOLD_STATE.lock().unwrap_or_else(|e| e.into_inner());
    // Everything below needs a Dioxus runtime (the fold state is a global signal).
    fn app() -> Element {
        crate::fold::collapse_all();
        assert!(
            !crate::fold::is_open("insp-position-size"),
            "folded by default"
        );
        crate::fold::set_open("insp-position-size", true);
        assert!(crate::fold::is_open("insp-position-size"));
        let saved = crate::storage::read_setting("folds-open").unwrap_or_default();
        assert!(crate::fold::decode(&saved).contains(&"insp-position-size".to_string()));
        crate::fold::set_open("insp-position-size", false);
        assert!(!crate::fold::is_open("insp-position-size"));
        let saved = crate::storage::read_setting("folds-open").unwrap_or_default();
        assert!(!crate::fold::decode(&saved).contains(&"insp-position-size".to_string()));
        crate::fold::expand_all();
        assert!(crate::fold::is_open("insp-position-size"));
        crate::fold::collapse_all();
        assert!(!crate::fold::is_open("insp-position-size"));
        rsx! { crate::fold::Fold { id: "insp-position-size", title: "Position and size", "body" } }
    }
    let mut dom = VirtualDom::new(app);
    let dump = format!("{:?}", dom.rebuild_to_vec());
    assert!(
        dump.contains("fold closed"),
        "the block is drawn folded shut"
    );
    // And in the real Inspector, with nothing saved, the block is the closed one.
    crate::storage::write_setting("folds-open", "");
    let dump = render_dump(with_one(Kind::Text), vec![0], Vec::new());
    assert!(
        dump.contains("fold closed"),
        "Position and size is folded in the Inspector"
    );
}

#[test]
fn a_mixed_selection_with_a_locked_layer_cannot_be_deleted_or_duplicated() {
    use crate::inspector::title_menu::{TitleAction, run};
    let mut ed = with_one(Kind::Text);
    ed.duplicate(0).expect("copy");
    let _ = run(&mut ed, &[1], TitleAction::ToggleLock);
    let before = ed.document().elements.clone();
    assert!(run(&mut ed, &[0, 1], TitleAction::Delete).is_err());
    assert_eq!(ed.document().elements, before, "no layer was removed");
}

fn label_settings_html(document: reyin_model::label::LabelDocument) -> String {
    #[derive(Clone)]
    struct Start(std::rc::Rc<std::cell::RefCell<Option<Editor>>>);
    fn app() -> Element {
        let start = use_context::<Start>();
        let editor = use_signal(|| start.0.borrow_mut().take().expect("editor"));
        let selected = use_signal(|| None::<usize>);
        rsx! { crate::LabelSettings { editor, selected } }
    }
    let start = Start(std::rc::Rc::new(std::cell::RefCell::new(Some(
        Editor::new(document),
    ))));
    let mut dom = VirtualDom::new(app).with_root_context(start);
    dom.rebuild_in_place();
    dioxus_ssr::render(&dom)
}

/// S1: the stock kind is a radio group (one of two), not two toggle buttons.
#[test]
fn the_stock_kind_is_a_radio_group() {
    let html = label_settings_html(crate::test_label_document(40_000, 30_000));
    let group = html
        .split_once("id=\"label-stock-kind\"")
        .expect("the stock group")
        .1
        .split("</fieldset>")
        .next()
        .expect("group");
    assert!(group.contains("role=\"radiogroup\""), "{group}");
    assert_eq!(group.matches("type=\"radio\"").count(), 2, "{group}");
    assert!(group.contains("Separate labels") && group.contains("Continuous roll"));
    // The group stands alone: the stock choice is not a pair of toggle buttons.
    let stock = &group[..group.find("label-width").expect("the width box")];
    assert!(!stock.contains("aria-pressed"), "{stock}");
}

/// The stock choice carries a keyboard-reachable calibration tip for separate labels only.
#[test]
fn separate_labels_offer_a_calibration_tip() {
    let html = label_settings_html(crate::test_label_document(40_000, 30_000));
    assert!(html.contains("id=\"label-stock-help\""), "{html}");
    assert!(
        html.contains("<summary>Printer stops after the first label?</summary>"),
        "{html}"
    );
    assert!(
        html.contains("Calibrate the printer for this roll"),
        "{html}"
    );
    // No printer chosen: the tip does not point to a button that is not there.
    assert!(!html.contains("in Printer settings"), "{html}");
}

/// With a printer that calibrates on command, the tip names "Calibrate for this roll".
#[cfg(feature = "desktop")]
#[test]
fn the_calibration_tip_names_the_button_when_the_printer_offers_it() {
    fn app() -> Element {
        let device =
            reyin::sim::SimDevice::new(reyin::sim::Emulator::Tspl, "generic-tspl-203", "Sim");
        let observed = device.discovered();
        let choice =
            crate::printer_picker::encode_choice_for(&crate::printer_picker::PrinterEntry {
                id: "sim".into(),
                scan_bluetooth: false,
                name: "Sim".into(),
                address: "simulator".into(),
                needs_setup: false,
                profile_id: "generic-tspl-203".into(),
                device: observed.address.clone(),
                ids: observed.ids,
                candidates: Vec::new(),
            });
        let choice = use_signal(|| choice);
        use_context_provider(|| crate::PrinterChoice(choice));
        let editor = use_signal(|| Editor::new(crate::test_label_document(40_000, 30_000)));
        let selected = use_signal(|| None::<usize>);
        rsx! { crate::LabelSettings { editor, selected } }
    }
    let mut dom = VirtualDom::new(app);
    dom.rebuild_in_place();
    let html = dioxus_ssr::render(&dom);
    assert!(
        html.contains("or use Calibrate for this roll in Printer settings, then print again."),
        "{html}"
    );
}

/// S2: a roll that was always continuous becomes a common size, not a square.
/// Covers the length rule and the resize path. Not covered: the Stock radio's `onchange`
/// wiring, and `last_fixed` across an undo (undoing back to a roll does not refresh it).
#[test]
fn a_roll_switched_to_separate_labels_gets_a_common_length_not_a_square() {
    use crate::inspector::label::{resize_label, separate_length, size_key};
    assert_eq!(separate_length(None), 100.0);
    assert_eq!(
        separate_length(Some(30.0)),
        30.0,
        "a length it had is used again"
    );
    assert_eq!(separate_length(Some(5_000.0)), 1000.0);
    let mut ed = Editor::new(crate::test_label_document(62_000, 30_000));
    assert!(resize_label(&mut ed, 62.0, None));
    assert!(resize_label(&mut ed, 62.0, Some(separate_length(None))));
    let size = ed.document().media.size;
    assert_eq!((size.width, size.length), (Um(62_000), Some(Um(100_000))));
    assert_eq!(
        size_key(62.0, Some(100.0)),
        "62x100",
        "62 x 100 is a common size"
    );
}

/// S3: a size that matches no common size shows a Custom chip; a common size does not.
#[test]
fn a_size_matching_no_common_size_shows_a_custom_chip() {
    let custom = label_settings_html(crate::test_label_document(41_000, 33_000));
    assert!(
        custom.contains("label-size-custom") && custom.contains(">Custom<"),
        "{custom}"
    );
    let common = label_settings_html(crate::test_label_document(40_000, 30_000));
    assert!(!common.contains("label-size-custom"), "{common}");
}

/// S4: a size change is one undo step; the earlier history stays, and undo and redo
/// move the size back and forth.
#[test]
fn a_size_change_keeps_the_undo_history() {
    use crate::inspector::label::resize_label;
    let fresh = || Editor::new(crate::test_label_document(100_000, 150_000));
    let mut ed = fresh();
    let count = ed.document().elements.len();
    palette::add(&mut ed, Kind::Text).expect("add");
    let before = ed.document().media.size;
    assert!(resize_label(&mut ed, 62.0, Some(100.0)));
    assert_eq!(ed.document().media.size.width, Um(62_000));
    assert!(ed.undo().is_some(), "the size change undoes");
    assert_eq!(ed.document().media.size, before);
    assert_eq!(ed.document().elements.len(), count + 1, "the element stays");
    assert!(ed.redo().is_some());
    assert_eq!(ed.document().media.size.width, Um(62_000));
    // The edit before the resize is still in the history.
    assert!(ed.undo().is_some() && ed.undo().is_some());
    assert_eq!(ed.document().elements.len(), count);
    // A refused size changes nothing and adds no step.
    let mut ed = fresh();
    assert!(!resize_label(&mut ed, 0.0, Some(30.0)));
    assert!(ed.undo().is_none());
}

/// The QR panel end to end: a Text code becomes a Wi-Fi code through its chip and form.
/// The form stays a draft until it is complete, then the code is made in one undo step;
/// the typed password never enters the label, through Undo, Redo or the clipboard.
#[test]
fn a_wifi_form_makes_the_code_in_one_step_and_keeps_the_password_out_of_the_label() {
    install_test_converter();
    type Out = std::rc::Rc<std::cell::RefCell<Option<Signal<Editor>>>>;
    #[derive(Clone)]
    struct Start(std::rc::Rc<std::cell::RefCell<Option<Editor>>>, Out);
    fn app() -> Element {
        let start = use_context::<Start>();
        let editor = use_signal(|| start.0.borrow_mut().take().expect("editor"));
        *start.1.borrow_mut() = Some(editor);
        let selected = use_signal(|| Some(0usize));
        rsx! {
            crate::inspector::InspectorBody { editor, selected, indices: vec![0], warnings: Vec::new() }
        }
    }
    let out: Out = Out::default();
    let mut dom = VirtualDom::new(app).with_root_context(Start(
        std::rc::Rc::new(std::cell::RefCell::new(Some(with_one(Kind::Qr)))),
        out.clone(),
    ));
    let edits = dom.rebuild_to_vec();
    let editor = || out.borrow().expect("editor");
    let saved = |dom: &VirtualDom| {
        dom.in_runtime(|| reyin_editor_core::store::label_to_json(editor().read().document()))
    };
    let type_into = |dom: &mut VirtualDom, id: ElementId, text: &str| {
        dom.runtime().handle_event("input", form_event(text), id);
        dom.process_events();
        dom.runtime().handle_event("blur", focus_event(), id);
        dom.process_events();
    };
    let before = dom.in_runtime(|| editor().read().document().elements.clone());
    // The chip starts an empty form; nothing changes in the label yet.
    dom.runtime().handle_event(
        "click",
        click_event(),
        element_id(&edits, "insp-qr-chip-wifi"),
    );
    dom.process_events();
    let edits = dom.render_immediate_to_vec();
    assert_eq!(
        dom.in_runtime(|| editor().read().document().elements.clone()),
        before
    );
    let password = element_id(&edits, "insp-qr-password");
    type_into(&mut dom, element_id(&edits, "insp-qr-network"), "Home;Net");
    dom.render_immediate_to_vec();
    assert_eq!(
        dom.in_runtime(|| editor().read().document().elements.clone()),
        before,
        "a form without its password is still a draft"
    );
    type_into(&mut dom, password, "correct horse 42");
    dom.render_immediate_to_vec();
    let payload = dom.in_runtime(|| match &editor().read().document().elements[0] {
        LabelElement::Qr(q) => q.payload.clone(),
        other => panic!("not a QR code: {other:?}"),
    });
    assert_eq!(payload["format"], "wifi");
    assert_eq!(payload["ssid"], "Home;Net");
    assert_eq!(payload["password"], "{{wifi_password}}");
    assert!(!saved(&dom).contains("correct horse 42"), "made");
    // One Undo goes back to the Text code, with no password anywhere; Redo brings the value
    // back in memory only.
    dom.in_runtime(|| {
        editor().write().undo();
    });
    assert_eq!(
        dom.in_runtime(|| editor().read().document().elements.clone()),
        before
    );
    assert!(!saved(&dom).contains("correct horse 42"), "after undo");
    dom.in_runtime(|| {
        editor().write().redo();
    });
    assert!(!saved(&dom).contains("correct horse 42"), "after redo");
    let copied = dom.in_runtime(|| editor().read().copy_element(0).expect("copy"));
    assert!(
        !serde_json::to_string(&copied)
            .expect("json")
            .contains("correct horse 42")
    );
    let label = dom.in_runtime(|| {
        editor()
            .read()
            .resolve(&DataRecord::new())
            .expect("resolves")
    });
    assert!(label.contains_secrets, "printing knows a secret is inside");
}

/// The Wi-Fi template's code: its bound boxes read "Uses the ... box" with a button that
/// opens the Variables panel; the password box keeps password managers out; the Security
/// choices and the hidden-network tick change the code.
#[test]
fn the_wifi_template_form_points_to_its_boxes_and_its_choices_change_the_code() {
    install_test_converter();
    type Out = std::rc::Rc<std::cell::RefCell<Option<Signal<Editor>>>>;
    #[derive(Clone)]
    struct Start(std::rc::Rc<std::cell::RefCell<Option<Editor>>>, Out, usize);
    fn app() -> Element {
        let start = use_context::<Start>();
        let editor = use_signal(|| start.0.borrow_mut().take().expect("editor"));
        *start.1.borrow_mut() = Some(editor);
        let selected = use_signal(|| Some(start.2));
        rsx! {
            crate::inspector::InspectorBody { editor, selected, indices: vec![start.2], warnings: Vec::new() }
        }
    }
    let preset = reyin_editor_core::library::builtin_presets()
        .into_iter()
        .find(|p| p.id == "builtin:wifi")
        .expect("the Wi-Fi template");
    let mut ed = Editor::new(preset.document.clone()).with_date_clock(pinned_clock());
    for (key, value) in &preset.sample {
        ed.apply(Command::SetVariable {
            name: key.clone(),
            value: Some(value.clone()),
        })
        .expect("sample value");
    }
    let index = (ed.document().elements.iter())
        .position(|e| matches!(e, LabelElement::Qr(_)))
        .expect("a QR code");
    let out: Out = Out::default();
    let mut dom = VirtualDom::new(app).with_root_context(Start(
        std::rc::Rc::new(std::cell::RefCell::new(Some(ed))),
        out.clone(),
        index,
    ));
    let edits = dom.rebuild_to_vec();
    let editor = || out.borrow().expect("editor");
    let payload = |dom: &VirtualDom| {
        dom.in_runtime(|| match &editor().read().document().elements[index] {
            LabelElement::Qr(q) => q.payload.clone(),
            other => panic!("not a QR code: {other:?}"),
        })
    };
    let html = dioxus_ssr::render(&dom);
    // 1. Bound boxes are named, never shown as a raw reference.
    assert!(html.contains("Uses the Network name (SSID) box."), "{html}");
    assert!(html.contains("Go to the Network name (SSID) box"), "{html}");
    assert!(html.contains("Uses the Security box."), "{html}");
    assert!(!html.contains("value=\"{{network}}\""), "{html}");
    // 3. The password box: masked, and no password manager offers or saves it.
    let at = html
        .find("id=\"insp-qr-password\"")
        .expect("the password box");
    let tag = &html[html[..at].rfind('<').expect("tag start")..];
    let tag = &tag[..tag.find('>').expect("tag end")];
    for wanted in [
        "type=\"password\"",
        "autocomplete=\"new-password\"",
        "data-1p-ignore=\"true\"",
        "data-lpignore=\"true\"",
        "data-bwignore=\"true\"",
        "data-form-type=\"other\"",
    ] {
        assert!(tag.contains(wanted), "{wanted} in {tag}");
    }
    // The "Go to" button opens the Variables panel.
    assert!(!dom.in_runtime(|| crate::shell::flyout_open("variables")));
    dom.runtime().handle_event(
        "click",
        click_event(),
        element_id(&edits, "insp-qr-network-source"),
    );
    dom.process_events();
    assert!(dom.in_runtime(|| crate::shell::flyout_open("variables")));
    // 4. A Security choice replaces the bound box with the value picked, in the code.
    assert_eq!(payload(&dom)["security"], "{{security}}");
    let choices = buttons_after(&edits, "insp-qr-security");
    dom.runtime()
        .handle_event("click", click_event(), choices[1]);
    dom.process_events();
    dom.render_immediate_to_vec();
    assert_eq!(payload(&dom)["security"], "wep");
    assert_eq!(payload(&dom)["password"], "{{wifi_key}}");
    // The hidden-network tick sets a real boolean.
    assert_eq!(payload(&dom)["hidden"], serde_json::Value::Bool(false));
    let hidden = element_id(&edits, "insp-qr-hidden");
    dom.runtime()
        .handle_event("change", form_event("true"), hidden);
    dom.process_events();
    assert_eq!(payload(&dom)["hidden"], serde_json::Value::Bool(true));
}

/// The buttons of the segmented field `group`, in their order: the elements whose
/// `aria-pressed` is set after the group's id in this render.
fn buttons_after(edits: &dioxus::dioxus_core::Mutations, group: &str) -> Vec<ElementId> {
    let group = element_id(edits, group);
    let mut seen = false;
    let mut found = Vec::new();
    for edit in &edits.edits {
        if let Mutation::SetAttribute { name, id, .. } = edit {
            seen |= *id == group;
            if seen && *name == "aria-pressed" && *id != group {
                found.push(*id);
            }
        }
    }
    found
}

/// A ValueField whose `value` prop the test can change, and the texts it applied.
type FollowOut = (
    std::rc::Rc<std::cell::RefCell<Option<Signal<String>>>>,
    std::rc::Rc<std::cell::RefCell<Vec<String>>>,
);

fn following_value_dom() -> (VirtualDom, ElementId, FollowOut) {
    #[derive(Clone)]
    struct Shared(FollowOut);
    fn app() -> Element {
        let shared = use_context::<Shared>().0;
        let value = use_signal(|| "1".to_string());
        *shared.0.borrow_mut() = Some(value);
        let applied = shared.1.clone();
        rsx! {
            crate::inspector::fields::ValueField {
                id: "vf-follow",
                label: "Value",
                value: value(),
                on_commit: move |text: String| {
                    applied.borrow_mut().push(text);
                    Ok(())
                },
            }
        }
    }
    let out: FollowOut = Default::default();
    let mut dom = VirtualDom::new(app).with_root_context(Shared(out.clone()));
    let edits = dom.rebuild_to_vec();
    let id = element_id(&edits, "vf-follow");
    (dom, id, out)
}

/// Change the value the label gives the box, then let the render and the effect it
/// triggers settle; returns the box's `value` attribute as last drawn.
fn set_followed_value(
    dom: &mut VirtualDom,
    out: &FollowOut,
    id: ElementId,
    text: &str,
) -> Option<String> {
    let mut signal = out.0.borrow().expect("value signal");
    dom.in_runtime(|| signal.set(text.to_string()));
    let mut shown = None;
    for _ in 0..3 {
        dom.process_events();
        let edits = dom.render_immediate_to_vec();
        shown = attribute(&edits, id, "value").or(shown);
    }
    shown
}

#[test]
fn a_value_box_follows_a_value_the_label_changes_outside_it() {
    install_test_converter();
    let (mut dom, id, out) = following_value_dom();
    let shown = set_followed_value(&mut dom, &out, id, "11");
    assert_eq!(shown.as_deref(), Some("11"));
}

#[test]
fn a_focused_untouched_value_box_follows_and_leaving_it_writes_nothing_back() {
    install_test_converter();
    let (mut dom, id, out) = following_value_dom();
    dom.runtime().handle_event("focus", focus_event(), id);
    dom.process_events();
    // A background print moves the Counter on while the box has the focus.
    let shown = set_followed_value(&mut dom, &out, id, "11");
    assert_eq!(shown.as_deref(), Some("11"));
    dom.runtime().handle_event("blur", focus_event(), id);
    dom.process_events();
    assert!(out.1.borrow().is_empty(), "the old value was written back");
}

#[test]
fn a_focused_edited_value_box_keeps_what_was_typed() {
    install_test_converter();
    let (mut dom, id, out) = following_value_dom();
    dom.runtime().handle_event("focus", focus_event(), id);
    dom.process_events();
    dom.runtime().handle_event("input", form_event("9"), id);
    dom.process_events();
    let shown = set_followed_value(&mut dom, &out, id, "11");
    assert_ne!(shown.as_deref(), Some("11"));
    dom.runtime().handle_event("blur", focus_event(), id);
    dom.process_events();
    assert_eq!(*out.1.borrow(), vec!["9".to_string()]);
}

#[test]
fn a_value_error_in_the_variables_panel_clears_when_a_valid_value_is_accepted() {
    use reyin_model::label::{VariableDecl, VariableKind};
    install_test_converter();
    fn app() -> Element {
        let editor = use_signal(|| {
            let mut editor = Editor::new(crate::test_label_document(40_000, 30_000));
            editor
                .add_variable(
                    VariableDecl {
                        key: "price".into(),
                        kind: VariableKind::Number { pattern: None },
                        label: "price".into(),
                        required: false,
                        default: Some(serde_json::json!(12.5)),
                    },
                    0,
                )
                .expect("add");
            editor
        });
        let selected = use_signal(|| None::<usize>);
        rsx! { crate::variables::VariableTable { editor, selected } }
    }
    let mut dom = VirtualDom::new(app);
    let edits = dom.rebuild_to_vec();
    let id = element_id(&edits, "data-variables-price");
    let page = |dom: &mut VirtualDom| {
        dom.render_immediate(&mut dioxus::dioxus_core::NoOpMutations);
        dioxus_ssr::render(dom)
    };
    dom.runtime().handle_event("change", form_event("abc"), id);
    dom.process_events();
    assert!(page(&mut dom).contains("Enter a number, for example 12.5."));
    dom.runtime()
        .handle_event("change", form_event("13.25"), id);
    dom.process_events();
    assert!(
        !page(&mut dom).contains("Enter a number"),
        "the message stays after a valid value"
    );
}

#[test]
fn a_queue_row_title_keeps_a_readable_width_and_the_controls_wrap_below_it() {
    let css = include_str!("styles/queue.css");
    let rule = css
        .lines()
        .find(|line| line.starts_with(".cq-main "))
        .expect("the title rule");
    assert!(rule.contains("flex:1 1 12rem"), "{rule}");
    assert!(rule.contains("min-width:min(12rem,100%)"), "{rule}");
    let row = css
        .lines()
        .find(|line| line.starts_with(".cq-item {"))
        .expect("the row rule");
    assert!(row.contains("flex-wrap:wrap"), "{row}");
}

#[test]
fn the_replace_bar_is_brought_into_view_when_it_opens() {
    let source = include_str!("library_panel.rs");
    let at = source.find("fn focus_confirm").expect("the focus helper");
    let body = &source[at..source[at..].find("\n}\n").map_or(source.len(), |n| at + n)];
    assert!(body.contains("recent-confirm-save"), "{body}");
    assert!(body.contains("scrollIntoView"), "{body}");
}

#[cfg(not(feature = "desktop"))]
#[test]
fn printer_setup_on_the_web_says_network_printers_need_the_desktop_app() {
    let source = include_str!("print_tab.rs");
    let start = source.find("id: \"printer-setup-title\"").expect("setup");
    let end = source[start..]
        .find("footer { class: \"setup-foot\"")
        .expect("foot")
        + start;
    assert!(
        source[start..end].contains("not_listed_hint(\"setup-printer-limits\")"),
        "the setup screen names what the web build cannot do"
    );
    assert!(
        include_str!("print_tab.rs")
            .contains("network printers by their address need the desktop app"),
        "the sentence names network printers"
    );
}

#[test]
fn a_stacked_queue_row_does_not_take_the_title_width_as_its_height() {
    let css = include_str!("styles/queue.css");
    assert!(css.contains(".cq.narrow .cq-main { flex:none; }"), "{css}");
}

#[test]
fn the_toast_stays_clear_of_the_print_button() {
    let css = include_str!("styles/shell.css");
    let shown = ":has(.screen:not([hidden]) .print-one-bottom)";
    let rule = css
        .lines()
        .find(|line| line.contains(&format!("\"wide\"]){shown} .toast-region")))
        .expect("the Print screen rule");
    assert!(rule.contains("right:auto"), "{rule}");
    // The hidden Print screen stays mounted and must not move the toast elsewhere.
    assert_eq!(css.matches(":has(").count(), css.matches(shown).count());
}
