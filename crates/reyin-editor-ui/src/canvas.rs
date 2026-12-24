//! Interactive label canvas: select, move, resize, rotate, snap and pan.
//!
//! The pure geometry, selection, snapping, ruler and marquee helpers live in the
//! canvas submodules and are unit-tested there. This file is the Dioxus
//! component: it turns pointer and keyboard input into those helpers, renders
//! the overlays (selection, handles, guides, marquee, rulers) and commits one
//! frame command per element on mouse-up so a drag never re-renders the preview.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use dioxus::prelude::*;
use reyin_editor_core::Editor;
use reyin_model::geometry::{Rect, Rotation};
use reyin_model::label::Element as LabelElement;

use crate::render_preview;

pub(crate) mod geometry;
pub(crate) mod marquee;
pub(crate) mod rulers;
pub(crate) mod selection;
pub(crate) mod snap;

use geometry::{FramePx, HANDLES, mm_to_px, px_to_mm};
pub use geometry::{Handle, PREVIEW_DPI, hit_test, move_frame, px_to_um, resize_frame, um_to_px};
use marquee::Marquee;
use selection::{Selection, publish as publish_selection};
use snap::SnapGuide;

/// The screen size of a resize handle and the rotation handle.
const HANDLE_SCREEN_PX: f64 = 8.0;
const ROTATION_HANDLE_SCREEN_PX: f64 = 16.0;
/// The rotation handle sits 24 px above the selection's top edge.
const ROTATION_GAP_SCREEN_PX: f64 = 24.0;
/// Where the rotation handle's top edge sits, relative to the element's own top (layer pixels).
/// Normally it is [`ROTATION_GAP_SCREEN_PX`] above the element; an element so near the top of the
/// label that the handle would sit under the ruler or off the label puts it the same distance
/// below instead, where it does not cover the text (MO-5L, L5).
fn rotation_handle_top(frame_y: f64, frame_h: f64, page_h: f64, zoom: f64) -> f64 {
    let half = ROTATION_HANDLE_SCREEN_PX / 2.0;
    let need = (ROTATION_GAP_SCREEN_PX + half) / zoom;
    let room_below = page_h - (frame_y + frame_h);
    if frame_y < need && room_below >= need {
        frame_h + (ROTATION_GAP_SCREEN_PX - half) / zoom
    } else {
        -(ROTATION_GAP_SCREEN_PX + half) / zoom
    }
}

/// How far an element may be moved before a press counts as a drag.
const DRAG_START_PX: f64 = 2.0;

/// How far above and left of its natural place a ruler sticks. The scroll area
/// pads the canvas by `--space-5`; a ruler stuck at `0` would sit that far inside
/// the edge and the label would scroll through the gap, over and around it.
const RULER_STICKY_INSET: &str = "calc(-1 * var(--space-5))";

/// The top ruler: stuck to the top edge, above the vertical ruler and the label.
fn ruler_h_style(size: f64, width: f64) -> String {
    format!(
        "position:sticky; top:{RULER_STICKY_INSET}; z-index:9; height:{size}px; width:{width}px; margin-left:{size}px;"
    )
}

/// The square where the two rulers meet: it stays in the corner, over both
/// rulers, so content scrolled on both axes never shows through it. It takes no
/// room of its own (the negative margin lets the top ruler share its row).
fn ruler_corner_style(size: f64) -> String {
    format!(
        "position:sticky; top:{RULER_STICKY_INSET}; left:{RULER_STICKY_INSET}; z-index:10; width:{size}px; height:{size}px; margin-bottom:-{size}px;"
    )
}

/// The left ruler: stuck to the left edge, above the label.
fn ruler_v_style(size: f64, height: f64) -> String {
    format!(
        "position:sticky; left:{RULER_STICKY_INSET}; top:0; z-index:8; width:{size}px; height:{height}px; flex:none;"
    )
}

/// The canvas accessibility contract. Kept as constants so a test can assert
/// them and the rendered attributes cannot drift from the documented values.
const CANVAS_TABINDEX: &str = "0";
const CANVAS_ROLE: &str = "application";
const CANVAS_ROLEDESCRIPTION: &str = "label canvas";

/// The id of the text element being typed into on the canvas, if any. An id
/// survives a reorder or another element's insertion, so a structural change
/// cannot move the typing box onto a different element. A double-click on a
/// text element puts the person straight into in-place typing (the same
/// apply-on-Enter-or-leave rule as the Inspector's Text field).
mod quick_edit;
mod text_palette;

static TEXT_EDIT_FLUSH: GlobalSignal<Option<(String, EventHandler<()>)>> = Signal::global(|| None);

pub(crate) fn flush_text_edit() {
    let flush = TEXT_EDIT_FLUSH.peek().as_ref().map(|(_, handler)| *handler);
    if let Some(flush) = flush {
        flush.call(());
    }
}

pub(crate) static TEXT_EDIT: GlobalSignal<Option<String>> = Signal::global(|| None);

/// What a double-click on a canvas element does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DoubleClick {
    /// A text element: type into it in place.
    EditText(usize),
    /// A text element that prints a variable: the words that matter are the
    /// variable's value, so open it in the Variables panel instead of showing
    /// the `{{...}}` template to the person.
    EditValue { index: usize, key: String },
    /// Any other element: open the Inspector at its content section, or at its
    /// top when the kind has no editable content.
    ShowContent {
        index: usize,
        fold: Option<&'static str>,
    },
}

/// The action of a double-click on the element at `index`. `shown` are the
/// declared variables a text prints. Text types in place (or, when it prints a
/// variable, opens that variable's value) unless the layer is locked (locked is read-only, so it opens the Inspector
/// instead); every other kind opens the Inspector, at its content section when
/// it has one and at its top otherwise (a group, a picture, a 2D code or raw
/// printer commands).
pub(crate) fn double_click_action(
    index: usize,
    element: &LabelElement,
    shown: &[String],
) -> Option<DoubleClick> {
    match element {
        LabelElement::Text(t) if !t.common.locked => Some(match shown.first() {
            Some(key) => DoubleClick::EditValue {
                index,
                key: key.clone(),
            },
            None => DoubleClick::EditText(index),
        }),
        other => Some(DoubleClick::ShowContent {
            index,
            fold: crate::inspector::content_fold(other),
        }),
    }
}

/// The double-click action for the element at `index` of `editor`'s label, with the
/// variables its text really prints (the ones the Variables panel can set).
pub(crate) fn double_click_for(editor: &Editor, index: usize) -> Option<DoubleClick> {
    let element = editor.document().elements.get(index)?;
    let shown = match element {
        LabelElement::Text(t) => crate::variables::values_of_text(editor, &t.text),
        _ => Vec::new(),
    };
    double_click_action(index, element, &shown)
}

/// Position and cursor of a resize handle whose half-size is half label pixels
/// (so a handle keeps the same size on screen at any zoom).
fn handle_style(handle: Handle, half: f64) -> String {
    let n = format!("-{half}px");
    let m = format!("-{half}px");
    match handle {
        Handle::Nw => format!("left:{n}; top:{n}; cursor:nwse-resize;"),
        Handle::N => format!("left:50%; top:{n}; margin-left:{m}; cursor:ns-resize;"),
        Handle::Ne => format!("right:{n}; top:{n}; cursor:nesw-resize;"),
        Handle::E => format!("right:{n}; top:50%; margin-top:{m}; cursor:ew-resize;"),
        Handle::Se => format!("right:{n}; bottom:{n}; cursor:nwse-resize;"),
        Handle::S => format!("left:50%; bottom:{n}; margin-left:{m}; cursor:ns-resize;"),
        Handle::Sw => format!("left:{n}; bottom:{n}; cursor:nesw-resize;"),
        Handle::W => format!("left:{n}; top:50%; margin-top:{m}; cursor:ew-resize;"),
    }
}

/// The rendered label picture and its size, or why it could not be drawn.
#[derive(Clone, PartialEq)]
pub struct PreviewView {
    src: Option<String>,
    w: f64,
    h: f64,
    /// Width of the picture in its own pixels (one per printer dot); `w` is the same
    /// width in canvas pixels, so `w / dots_w` is how far the canvas stretches it.
    dots_w: f64,
    err: String,
    /// What the canvas says above the picture: which values to type before the whole
    /// label shows (a label saved without its values). Empty for a complete label.
    pub(crate) note: String,
    /// Elements the engine cannot draw: (id, reason). The rest still draw.
    pub(crate) failures: Vec<(String, String)>,
    /// Layout warnings of the last successful draw.
    pub(crate) warnings: Vec<reyin_render::LayoutWarning>,
}

impl PreviewView {
    fn failed(err: String) -> Self {
        Self {
            src: None,
            w: 0.0,
            h: 0.0,
            dots_w: 0.0,
            err,
            note: String::new(),
            failures: Vec::new(),
            warnings: Vec::new(),
        }
    }
}

/// Whether the canvas shows the picture at least as large as its own pixels (one or
/// more CSS pixel per printer dot), the case where smooth scaling makes text blurry.
/// At exactly one CSS pixel per dot nearest-neighbour is identical to smooth on a
/// 1x screen and perfectly crisp on a 2x (retina) screen, where it is two device
/// pixels per dot; the device pixel ratio itself is not known here.
fn image_is_magnified(canvas_w: f64, dots_w: f64, zoom: f64) -> bool {
    dots_w > 0.0 && canvas_w / dots_w * zoom >= 1.0 - 1e-9
}

/// Most pixels a high-resolution display picture may have (it is drawn only for show,
/// and built on the UI thread on every edit, so it stays modest: a 100 x 150 mm label
/// at 203 dpi gets 2x, a 40 x 30 mm label up to 8x).
const HIRES_MAX_PIXELS: f64 = 6_000_000.0;
/// Largest resolution multiple for the display picture.
const HIRES_MAX_FACTOR: u32 = 8;

/// How many times the label's own resolution the canvas should draw its picture at so
/// text stays sharp at this zoom: 1 when the picture is shown smaller than its own
/// pixels, else the power of two that gives about two image pixels per screen pixel
/// (a retina screen has two device pixels per CSS pixel), reduced to fit the pixel
/// budget. `canvas_w` is the label width in canvas pixels, `dots_w` and `dots_h` the
/// picture size in its own pixels.
pub(crate) fn hires_factor(canvas_w: f64, dots_w: f64, dots_h: f64, zoom: f64) -> u32 {
    if dots_w <= 0.0 || dots_h <= 0.0 || !zoom.is_finite() {
        return 1;
    }
    let ratio = canvas_w / dots_w * zoom; // CSS pixels per printer dot
    let wanted = (ratio * 2.0).ceil();
    if wanted <= 1.0 {
        return 1;
    }
    let mut k = (wanted as u32).next_power_of_two().min(HIRES_MAX_FACTOR);
    while k > 1 && dots_w * dots_h * f64::from(k) * f64::from(k) > HIRES_MAX_PIXELS {
        k /= 2;
    }
    k
}

/// A zoom safe to divide by.
fn zoom_for_ui(zoom: f64) -> f64 {
    if zoom.is_finite() && zoom > 0.0 {
        zoom
    } else {
        1.0
    }
}

/// The name a screen reader reads for one label element: its kind, its id, the
/// text of a text element, its place in the layer stack and whether it is locked.
pub(crate) fn element_accessible_name(
    editor: &reyin_editor_core::Editor,
    element: &LabelElement,
    index: usize,
    total: usize,
    failure: Option<&str>,
) -> String {
    let common = element.common();
    let mut name = format!("{} {}", crate::layers_panel::kind_name(element), common.id);
    if let LabelElement::Text(text) = element {
        // Words and variable names, never the raw `{{...}}` template.
        let flat = editor.plain_template_text(&text.text);
        if !flat.is_empty() {
            let shown: String = flat.chars().take(40).collect();
            let more = if flat.chars().count() > 40 { "..." } else { "" };
            name.push_str(&format!(": {shown}{more}"));
        }
    }
    name.push_str(&format!(", layer {} of {total}", index + 1));
    if common.locked {
        name.push_str(", locked");
    }
    if failure.is_some() {
        name.push_str(", cannot be drawn");
    }
    name
}

/// What the polite live region says after the selection changes.
pub(crate) fn selection_announcement(count: usize, primary_name: Option<&str>) -> String {
    match (count, primary_name) {
        (0, _) => "No elements selected".to_string(),
        (1, Some(name)) => format!("1 element selected: {name}"),
        (1, None) => "1 element selected".to_string(),
        (n, _) => format!("{n} elements selected"),
    }
}

/// What a key does on the focused entry of the accessible element list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ListKey {
    /// Move focus to the entry for this element; `extend` adds it to the selection.
    Move { to: usize, extend: bool },
    /// Select this entry's element, replacing the selection.
    Select,
    /// Add this entry's element to the selection or take it out.
    Toggle,
}

/// Map a key on a list entry to its action. `items` are the element indices in
/// list order and `current` is the focused entry's element. Keys it does not
/// own (Tab, the canvas shortcuts) return `None` and carry on to the canvas.
fn list_key(
    items: &[usize],
    current: usize,
    key: &str,
    command: bool,
    shift: bool,
) -> Option<ListKey> {
    let at = items.iter().position(|i| *i == current)?;
    let last = items.len() - 1;
    let target = match key {
        "ArrowDown" => (at + 1).min(last),
        "ArrowUp" => at.saturating_sub(1),
        "Home" => 0,
        "End" => last,
        " " | "Spacebar" if command => return Some(ListKey::Toggle),
        " " | "Spacebar" | "Enter" => return Some(ListKey::Select),
        _ => return None,
    };
    Some(ListKey::Move {
        to: items[target],
        extend: shift,
    })
}

/// The selection after a list key. Moving focus alone leaves it as it is.
fn selection_after(selection: &Selection, current: usize, key: ListKey) -> Selection {
    let mut next = selection.clone();
    match key {
        ListKey::Move { to, extend: true } => next.add(to),
        ListKey::Move { extend: false, .. } => {}
        ListKey::Select => next.set_single(current),
        ListKey::Toggle => next.toggle(current),
    }
    next
}

/// The one entry of the list that is a Tab stop: the one last focused, else the
/// primary element, else the first. Every other entry is skipped by Tab.
fn list_tab_stop(items: &[usize], active: Option<usize>, primary: Option<usize>) -> Option<usize> {
    [active, primary]
        .into_iter()
        .flatten()
        .find(|i| items.contains(i))
        .or_else(|| items.first().copied())
}

fn list_entry_id(index: usize) -> String {
    format!("canvas-a11y-{index}")
}

fn focus_list_entry(index: usize) {
    run_script(&format!(
        "(() => {{ const el = document.getElementById('{}'); if (el) el.focus({{ preventScroll: true }}); }})()",
        list_entry_id(index)
    ));
}

/// Run a script built here from numbers and fixed ids only (no document text), ignoring its result.
/// The one place besides [`canvas_dom`] that calls `document::eval` in this file.
fn run_script(script: &str) {
    let _ = document::eval(script);
}

/// One canvas overlay: where an element draws on the label picture.
struct Overlay {
    index: usize,
    id: String,
    name: String,
    frame: FramePx,
    origin: Rect,
    selected: bool,
    primary: bool,
    locked: bool,
    cursor: &'static str,
    failure: Option<String>,
}

/// What a mouse drag is doing.
#[derive(Clone, Debug, PartialEq)]
enum DragMode {
    Move,
    Resize(Handle),
    Rotate,
    Marquee { additive: bool },
    Pan,
    Guide { axis: snap::Axis, existing_mm: f64 },
}

/// The live drag; the preview is not re-rendered while this exists.
#[derive(Clone, Debug)]
struct DragState {
    mode: DragMode,
    start_page: (f64, f64),
    start_client: (f64, f64),
    start_local: (f64, f64),
    /// The model frames and physical footprints when the drag started.
    origin_frames: Vec<(usize, Rect, FramePx)>,
    live_frames: Vec<(usize, Rect)>,
    rotation: Rotation,
    guide_px: f64,
    moved: bool,
}

impl DragState {
    fn live_frame(&self, index: usize) -> Option<Rect> {
        self.live_frames
            .iter()
            .find(|(i, _)| *i == index)
            .map(|(_, frame)| *frame)
    }

    /// The frames that actually moved this drag. A click without a move commits
    /// nothing, so it must not push a no-op undo step.
    fn changed_frames(&self) -> impl Iterator<Item = (usize, Rect)> + '_ {
        self.live_frames.iter().filter_map(move |(index, live)| {
            let origin = self
                .origin_frames
                .iter()
                .find(|(i, _, _)| i == index)
                .map(|(_, frame, _)| *frame)?;
            (*live != origin).then_some((*index, *live))
        })
    }
}

/// Focus the canvas so the richer shortcut set (multi-select, select all, plain
/// zoom keys) applies; the shell's keyzone stays the Tab stop.
fn focus_canvas() {
    let _ = canvas_dom(CanvasDom::Focus);
}

/// The scripts that place the popovers: the shared placement functions come first,
/// because the page evaluates each script on its own.
const PLACE_TEXT_PALETTE: &str = concat!(
    include_str!("canvas/popover_place.js"),
    include_str!("canvas/text_palette.js")
);
const PLACE_QUICK_EDITOR: &str = concat!(
    include_str!("canvas/popover_place.js"),
    include_str!("canvas/quick_edit.js")
);

enum CanvasDom {
    Focus,
    PlaceTextPalette,
    PlaceQuickEditor,
}

fn canvas_dom(operation: CanvasDom) -> document::Eval {
    document::eval(match operation {
        CanvasDom::Focus => {
            "(() => { const el = document.getElementById('reyin-canvas'); if (el) el.focus({ preventScroll: true }); })()"
        }
        CanvasDom::PlaceTextPalette => PLACE_TEXT_PALETTE,
        CanvasDom::PlaceQuickEditor => PLACE_QUICK_EDITOR,
    })
}

/// Scroll the canvas workspace by a screen-pixel delta (pan).
fn scroll_workspace(dx: f64, dy: f64, ui_scale: f64) {
    let ui_scale = if ui_scale > 0.0 { ui_scale } else { 1.0 };
    let script = format!(
        "(() => {{ const ws = document.querySelector('.canvas-wrap .workspace') || document.querySelector('.workspace'); if (!ws) return; ws.scrollLeft -= {}; ws.scrollTop -= {}; }})()",
        dx / ui_scale,
        dy / ui_scale
    );
    run_script(&script);
}

/// Keep the point under the pointer fixed while the zoom changes.
fn anchor_zoom(client: Option<(f64, f64)>) {
    let point = match client {
        Some((x, y)) => format!("{{ x: {x}, y: {y} }}"),
        None => "null".to_string(),
    };
    let script = format!(
        "(() => {{
            const ws = document.querySelector('.canvas-wrap .workspace') || document.querySelector('.workspace');
            if (!ws) return;
            const frame = ws.querySelector('.canvas-frame');
            if (!frame) return;
            const before = frame.getBoundingClientRect();
            const hit = {point} || {{ x: before.left + before.width / 2, y: before.top + before.height / 2 }};
            const fx = (hit.x - before.left) / Math.max(before.width, 1);
            const fy = (hit.y - before.top) / Math.max(before.height, 1);
            requestAnimationFrame(() => requestAnimationFrame(() => {{
                const el = ws.querySelector('.canvas-frame');
                if (!el) return;
                const after = el.getBoundingClientRect();
                ws.scrollLeft += (after.left + fx * after.width) - hit.x;
                ws.scrollTop += (after.top + fy * after.height) - hit.y;
            }}));
        }})()"
    );
    run_script(&script);
}

/// The zoom presets, smallest first.
const ZOOM_PRESETS: [u32; 10] = [25, 50, 75, 100, 150, 200, 300, 400, 600, 800];

/// The next preset up or down from the current effective zoom. At the ends the
/// choice stays there.
fn zoom_step(effective_percent: f64, direction: i32) -> u32 {
    if direction > 0 {
        ZOOM_PRESETS
            .iter()
            .copied()
            .find(|preset| f64::from(*preset) > effective_percent + 0.5)
            .unwrap_or(ZOOM_PRESETS[ZOOM_PRESETS.len() - 1])
    } else {
        ZOOM_PRESETS
            .iter()
            .rev()
            .copied()
            .find(|preset| f64::from(*preset) < effective_percent - 0.5)
            .unwrap_or(ZOOM_PRESETS[0])
    }
}

/// Zoom from the toolbar: direction 0 fits, 1 and -1 step through the presets.
pub(crate) fn step_zoom(direction: i32, effective_percent: f64) {
    set_zoom(direction, effective_percent, None);
}

/// Set the zoom choice and keep the pointer point stable. Direction 0 means fit.
fn set_zoom(direction: i32, effective_percent: f64, client: Option<(f64, f64)>) {
    let choice = if direction == 0 {
        0
    } else {
        zoom_step(effective_percent, direction)
    };
    *crate::menu_bar::ZOOM_CHOICE.write() = choice;
    if direction != 0 {
        anchor_zoom(client);
    }
}

/// Whether a menu, dialog or browse window is open. Escape must close those
/// first, so the canvas does not steal it.
fn any_overlay_open() -> bool {
    crate::actions::MENU.peek().is_some()
        || crate::menu_bar::OPEN_MENU.peek().is_some()
        || crate::menu_bar::HELP.peek().is_some()
        || *crate::library_panel::BROWSE_OPEN.peek()
        || *crate::SETUP_OPEN.peek()
}

/// A keyboard intent on the focused canvas. Kept as a pure mapping so the
/// bindings can be unit-tested without a browser event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CanvasKey {
    /// Space pressed: arm panning (Space+drag or Space+arrows).
    SpaceDown,
    /// Alt+Space: add/remove the primary in the multi-selection.
    ToggleMember,
    /// Select all elements.
    SelectAll,
    /// Copy the selection.
    Copy,
    /// Cut the selection.
    Cut,
    /// Paste the canvas clipboard.
    Paste,
    /// Duplicate the selection.
    Duplicate,
    /// Delete the selected unlocked elements.
    Delete,
    /// Nudge the selection by (x, y) micrometres.
    Nudge(i32, i32),
    /// Move the keyboard primary among the selected elements (-1/1).
    CyclePrimary(i32),
    /// Fit the label in the workspace.
    ZoomFit,
    /// Zoom in.
    ZoomIn,
    /// Zoom out.
    ZoomOut,
    /// Pan the workspace by (x, y) screen pixels.
    Pan(i32, i32),
    /// Clear the selection (when no overlay owns Escape).
    Escape,
}

/// Map a key press to a canvas intent. Alt+Space is the selection toggle
/// (Cmd+Space is macOS Spotlight, Ctrl+Space is an IME toggle); the brackets
/// cycle the primary without collapsing a multi-selection; Space+arrows pan.
pub(crate) fn canvas_key_intent(
    key: &str,
    command: bool,
    alt: bool,
    shift: bool,
    space_held: bool,
) -> Option<CanvasKey> {
    let is_space = key == " " || key == "Spacebar";
    if is_space && alt {
        return Some(CanvasKey::ToggleMember);
    }
    if is_space && !command {
        return Some(CanvasKey::SpaceDown);
    }
    if command {
        return match key.to_ascii_lowercase().as_str() {
            "a" => Some(CanvasKey::SelectAll),
            "c" => Some(CanvasKey::Copy),
            "x" => Some(CanvasKey::Cut),
            "v" => Some(CanvasKey::Paste),
            "d" if !cfg!(feature = "desktop") => Some(CanvasKey::Duplicate),
            _ => None,
        };
    }
    let nudge = if shift {
        crate::actions::NUDGE_BIG_UM
    } else {
        crate::actions::NUDGE_SMALL_UM
    };
    match key {
        "Escape" => Some(CanvasKey::Escape),
        "Delete" | "Backspace" => Some(CanvasKey::Delete),
        "ArrowLeft" if space_held => Some(CanvasKey::Pan(-40, 0)),
        "ArrowRight" if space_held => Some(CanvasKey::Pan(40, 0)),
        "ArrowUp" if space_held => Some(CanvasKey::Pan(0, -40)),
        "ArrowDown" if space_held => Some(CanvasKey::Pan(0, 40)),
        "ArrowLeft" => Some(CanvasKey::Nudge(-nudge, 0)),
        "ArrowRight" => Some(CanvasKey::Nudge(nudge, 0)),
        "ArrowUp" => Some(CanvasKey::Nudge(0, -nudge)),
        "ArrowDown" => Some(CanvasKey::Nudge(0, nudge)),
        "[" => Some(CanvasKey::CyclePrimary(-1)),
        "]" => Some(CanvasKey::CyclePrimary(1)),
        "0" => Some(CanvasKey::ZoomFit),
        "+" | "=" => Some(CanvasKey::ZoomIn),
        "-" | "_" => Some(CanvasKey::ZoomOut),
        _ => None,
    }
}

/// Handle a key press on the focused canvas. Returns whether it was used.
fn handle_canvas_key(
    e: &KeyboardEvent,
    mut editor: Signal<Editor>,
    selected: Signal<Option<usize>>,
    mut space: Signal<bool>,
    zoom: f64,
    pointer: Signal<Option<(f64, f64)>>,
) -> bool {
    let modifiers = e.modifiers();
    let command = modifiers.meta() || modifiers.ctrl();
    let Some(intent) = canvas_key_intent(
        &e.key().to_string(),
        command,
        modifiers.alt(),
        modifiers.shift(),
        space(),
    ) else {
        return false;
    };
    let indices = selection::SELECTION.read().indices();
    match intent {
        CanvasKey::SpaceDown => {
            space.set(true);
            true
        }
        CanvasKey::ToggleMember => {
            let mut next = selection::SELECTION.peek().clone();
            next.toggle_primary();
            publish_selection(selected, next);
            true
        }
        CanvasKey::SelectAll => {
            let len = editor.read().document().elements.len();
            let mut next = selection::SELECTION.peek().clone();
            next.select_all(len);
            publish_selection(selected, next);
            true
        }
        CanvasKey::Copy => {
            crate::actions::run(editor, selected, crate::actions::Action::Copy);
            true
        }
        CanvasKey::Cut => {
            crate::actions::run(editor, selected, crate::actions::Action::Cut);
            true
        }
        CanvasKey::Paste => {
            crate::actions::run(editor, selected, crate::actions::Action::Paste);
            true
        }
        CanvasKey::Duplicate => {
            crate::actions::run(editor, selected, crate::actions::Action::Duplicate);
            true
        }
        CanvasKey::Delete => {
            crate::actions::run(editor, selected, crate::actions::Action::Delete);
            true
        }
        CanvasKey::Nudge(dx, dy) => {
            if !indices.is_empty() {
                crate::actions::canvas::nudge_selection(&mut editor.write(), &indices, dx, dy);
            }
            true
        }
        CanvasKey::CyclePrimary(direction) => {
            let len = editor.read().document().elements.len();
            let mut next = selection::SELECTION.peek().clone();
            next.cycle_primary(len, direction);
            publish_selection(selected, next);
            true
        }
        CanvasKey::ZoomFit => {
            set_zoom(0, zoom * 100.0, None);
            true
        }
        CanvasKey::ZoomIn => {
            set_zoom(1, zoom * 100.0, *pointer.peek());
            true
        }
        CanvasKey::ZoomOut => {
            set_zoom(-1, zoom * 100.0, *pointer.peek());
            true
        }
        CanvasKey::Pan(dx, dy) => {
            let ui_scale = f64::from(crate::view_scale::UI_SCALE()) / 100.0;
            scroll_workspace(-f64::from(dx), -f64::from(dy), ui_scale);
            true
        }
        CanvasKey::Escape => {
            if any_overlay_open() {
                return false;
            }
            publish_selection(selected, Selection::default());
            true
        }
    }
}

/// What chrome the canvas must render for a preview state and view settings.
/// The canvas body, label picture and preview error are always rendered; only
/// the two ruler elements depend on the Rulers toggle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CanvasChrome {
    show_rulers: bool,
    show_canvas: bool,
    show_preview_error: bool,
}

fn canvas_chrome(has_preview: bool, rulers_on: bool) -> CanvasChrome {
    CanvasChrome {
        show_rulers: has_preview && rulers_on,
        show_canvas: true,
        show_preview_error: !has_preview,
    }
}

/// Settle the whole text draft as one undo step, keeping current placement.
fn commit_canvas_draft(
    editor: Signal<Editor>,
    mut next: reyin_model::label::TextElement,
    printer_dpi: Option<u16>,
) {
    let index = text_edit_index(&editor.peek(), &next.common.id);
    if let Some(index) = index {
        let current = editor.peek().document().elements.get(index).cloned();
        if let Some(LabelElement::Text(current)) = current
            && !current.common.locked
        {
            next.common = current.common.clone();
            if next != current
                && let Err(error) = crate::props_panel::try_element_with_settle(
                    editor,
                    index,
                    LabelElement::Text(next),
                    printer_dpi,
                )
            {
                crate::ui::toast::push(crate::ui::toast::ToastKind::Warning, error);
            }
        }
    }
}

/// The index of the text element with this id, if it is still a text element.
/// The typing box follows the id across reorders and other insertions.
fn text_edit_index(editor: &Editor, id: &str) -> Option<usize> {
    editor
        .document()
        .elements
        .iter()
        .position(|element| element.common().id == id && matches!(element, LabelElement::Text(_)))
}

/// What one key in the in-place text field means. Enter applies, Shift+Enter
/// adds a line (on a phone Return adds it and leaving the box applies), Escape keeps the old text; an input method mid-composition owns
/// the key until it finishes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TextEditKey {
    Apply,
    Cancel,
    Newline,
    Ignore,
}

/// Map a key press in the in-place text field to its action.
pub(crate) fn text_edit_key(key: &str, shift: bool, composing: bool) -> TextEditKey {
    match key {
        "Escape" if !composing => TextEditKey::Cancel,
        "Enter" if composing => TextEditKey::Ignore,
        "Enter" if shift => TextEditKey::Newline,
        "Enter" if crate::inspector::fields::ENTER_APPLIES => TextEditKey::Apply,
        // A phone keyboard has no Shift+Enter: Return adds a line and leaving the box applies.
        "Enter" => TextEditKey::Newline,
        _ => TextEditKey::Ignore,
    }
}

/// End an in-place edit: apply the draft unless it was cancelled, then close
/// the box. Used by Enter, Escape, blur and an unmount that comes first.
#[cfg(test)]
fn finish_text_edit(
    editor: Signal<Editor>,
    index: usize,
    printer_dpi: Option<u16>,
    cancelled: bool,
    draft: String,
) {
    if !cancelled {
        let element = editor.peek().document().elements.get(index).cloned();
        if let Some(LabelElement::Text(mut element)) = element {
            reyin_editor_core::text_runs::set_text(&mut element, &draft);
            element.underline = true;
            commit_canvas_draft(editor, element, printer_dpi);
        }
    }
    *TEXT_EDIT.write() = None;
}

/// Whether Cmd/Ctrl with this key formats the selection in the typing box
/// (B, I and U; the Help list checks it).
pub(crate) fn text_format_key(key: &str) -> bool {
    text_palette::format_key(key).is_some()
}

/// Canvas pixels per typographic point in the typing box.
fn typing_px_per_pt() -> f64 {
    f64::from(PREVIEW_DPI) / 72.0
}

/// The CSS text-align value for a label alignment (the typing box mirrors it).
fn text_align_css(align: reyin_model::label::HAlign) -> &'static str {
    use reyin_model::label::HAlign;
    match align {
        HAlign::Left => "left",
        HAlign::Center => "center",
        HAlign::Right => "right",
        HAlign::Justify => "justify",
    }
}

/// Own the text and its formatting as one draft and commit through the same
/// drawable-element path used by the Inspector.
#[component]
fn CanvasTextEditor(
    editor: Signal<Editor>,
    index: usize,
    printer_dpi: Option<u16>,
    zoom: f64,
) -> Element {
    let start = {
        let ed = editor.read();
        let Some(LabelElement::Text(text)) = ed.document().elements.get(index) else {
            return rsx! {};
        };
        text.clone()
    };
    let edit_id = start.common.id.clone();
    let session_id = use_hook(|| editor.peek().document().id);
    let id_for_finish = edit_id.clone();
    // The draft starts with the line endings the typing box has, so the offsets the
    // box reports count the characters of the draft.
    let opened = use_hook(|| {
        let mut text = start;
        text_palette::unix_newlines(&mut text);
        std::rc::Rc::new(text)
    });
    let draft = use_signal(|| (*opened).clone());
    // The last selection the typing box reported. The box owns it; this copy lives
    // as long as the session and is never stored.
    let mut selection = use_signal(|| None::<text_palette::TextSelection>);
    // The style a caret holds for the text typed next; also session-scoped.
    let mut pending = use_signal(|| None::<text_palette::Pending>);
    let mut finished = use_signal(|| false);
    let finish = EventHandler::new(move |cancel: bool| {
        if *finished.peek() {
            return;
        }
        finished.set(true);
        // A session that changed nothing commits nothing (not even its line endings).
        if !cancel && editor.peek().document().id == session_id && *draft.peek() != *opened {
            commit_canvas_draft(editor, draft.peek().clone(), printer_dpi);
        }
        let owns_flush = TEXT_EDIT_FLUSH
            .peek()
            .as_ref()
            .is_some_and(|(id, _)| id == &id_for_finish);
        if owns_flush {
            *TEXT_EDIT_FLUSH.write() = None;
        }
        if TEXT_EDIT.peek().as_ref() == Some(&id_for_finish) {
            *TEXT_EDIT.write() = None;
        }
    });
    use_hook(move || {
        *TEXT_EDIT_FLUSH.write() = Some((edit_id, EventHandler::new(move |_| finish.call(false))));
    });
    use_drop(move || finish.call(false));
    let current = draft.read();
    let dpi = reyin_editor_core::effective_dpi(editor.read().document().media.dpi, printer_dpi);
    let max_pt = reyin_editor_core::max_text_size_pt(dpi.y);
    let font = current.font.as_deref().unwrap_or("");
    // With styled parts the layer behind the box draws the text and the box shows
    // only its caret: both are then set in one weight, upright and without lines,
    // so every letter of the box is exactly over its letter in the layer.
    let styled = !text_palette::mirror_pieces(&current).is_empty();
    let (box_weight, box_italic, box_underline, box_strikethrough) = if styled {
        (text_palette::mirror_weight(&current), false, false, false)
    } else {
        (
            current.weight,
            current.italic,
            current.underline,
            current.strikethrough,
        )
    };
    rsx! {
        div {
            class: if styled { "canvas-text-editor styled" } else { "canvas-text-editor" },
            "data-inverse-zoom": "{1.0 / zoom.max(0.01)}",
            // App commits on focus outside the editing controls.
            onfocusin: move |event| event.stop_propagation(),
            onmounted: move |_| {
                let mut watcher = canvas_dom(CanvasDom::PlaceTextPalette);
                spawn(async move {
                    use text_palette::PaletteMessage;
                    // Until the script ends (the box is gone) or says the session did.
                    while let Ok(value) = watcher.recv::<serde_json::Value>().await {
                        match PaletteMessage::parse(&value) {
                            Some(PaletteMessage::Selection(reported, box_len)) => {
                                if *selection.peek() != Some(reported) {
                                    selection.set(Some(reported));
                                }
                                let mut waiting = *pending.peek();
                                text_palette::selection_reported(
                                    &mut waiting,
                                    reported,
                                    box_len,
                                    &draft.peek().text,
                                );
                                if waiting != *pending.peek() {
                                    pending.set(waiting);
                                }
                            }
                            Some(PaletteMessage::Format(attr, reported)) => {
                                selection.set(Some(reported));
                                text_palette::press_draft(draft, pending, Some(reported), attr);
                            }
                            Some(PaletteMessage::End) => {
                                finish.call(false);
                                break;
                            }
                            None => {}
                        }
                    }
                });
            },
            onkeydown: move |event| {
                let modifiers = event.modifiers();
                if (modifiers.meta() || modifiers.ctrl())
                    && matches!(event.key().to_string().to_ascii_lowercase().as_str(), "s" | "o" | "p") {
                    return;
                }
                event.stop_propagation();
                if event.key() == Key::Escape && !event.data().is_composing() {
                    event.prevent_default();
                    finish.call(true);
                }
            },
            if text_palette::RUN_MIRROR {
                text_palette::TextMirror { draft }
            }
            textarea {
                id: "canvas-text-edit",
                class: if current.invert { "canvas-text-edit-input invert" } else { "canvas-text-edit-input" },
                "data-font": "{font}", "data-point-size": "{current.size_pt}",
                // The canvas is drawn at PREVIEW_DPI pixels per inch whatever the label's
                // own resolution, so a point is PREVIEW_DPI / 72 canvas pixels: the
                // typing box shows the text at the size it prints.
                "data-px-per-pt": "{typing_px_per_pt()}",
                "data-line-spacing": "{current.line_spacing}",
                "data-align": "{text_align_css(current.align)}",
                "data-font-weight": "{box_weight}", "data-italic": "{box_italic}",
                "data-underline": "{box_underline}", "data-strikethrough": "{box_strikethrough}",
                autofocus: true, spellcheck: false,
                "aria-label": "Edit the text on the label",
                // The draft's styled runs follow each edit, so it commits with runs
                // that fit its text.
                oninput: move |event| text_palette::type_draft(draft, pending, &event.value()),
                onmousedown: move |event| event.stop_propagation(),
                onpointerdown: move |event| event.stop_propagation(),
                ondoubleclick: move |event| event.stop_propagation(),
                onkeydown: move |event| {
                    if text_edit_key(&event.key().to_string(), event.modifiers().shift(), event.data().is_composing()) == TextEditKey::Apply {
                        event.prevent_default();
                        event.stop_propagation();
                        finish.call(false);
                    }
                },
                "{current.text}"
            }
            text_palette::TextPalette { draft, max_pt, selection, pending }
        }
    }
}

/// The rendered label picture and its size, or why it could not be drawn.
#[component]
pub fn Canvas(
    mut editor: Signal<Editor>,
    selected: Signal<Option<usize>>,
    zoom: f64,
    view: Memo<PreviewView>,
) -> Element {
    let mut drag = use_signal(|| None::<DragState>);
    // The one pointer (mouse, finger or pen) that owns the drag in progress: moves and ends of
    // any other pointer are ignored, and a new press takes over (so a lost end never blocks).
    let mut active_pointer = use_signal(|| None::<i32>);
    let mut mark = use_signal(|| None::<Marquee>);
    let mut space = use_signal(|| false);
    // The list entry last focused: the list's one Tab stop. Focus never selects.
    let mut active_entry = use_signal(|| None::<usize>);
    let mut pointer = use_signal(|| None::<(f64, f64)>);
    let mut snap_guides = use_signal(Vec::<SnapGuide>::new);
    let mut guide_preview = use_signal(|| None::<f64>);
    let mut ruler_hover = use_signal(|| None::<f64>);
    let mut ruler_hover_v = use_signal(|| None::<f64>);
    let ui_scale = f64::from(crate::view_scale::UI_SCALE()) / 100.0;
    let settings = snap::SNAP();
    let guides = snap::GUIDES();

    let PreviewView {
        src,
        w: page_w,
        h: page_h,
        dots_w: preview_dots_w,
        err: preview_err,
        note: preview_note,
        failures: preview_failures,
        ..
    } = view();
    let has_preview = src.is_some();
    // The paper the label is printed on (P-19; display only, never printed).
    let (paper_style, paper_bg, paper_warn) =
        crate::paper_picker::paper_view(editor.read().document(), "#fff");
    let ink_css = paper_style.ink_css();
    let paper_named = editor.read().document().meta.paper.is_some();
    let zoom = zoom_for_ui(zoom);
    // The picture has one pixel per printer dot. When the canvas magnifies it, smooth
    // scaling blurs the text; nearest-neighbour keeps every dot crisp (and is what the
    // printer will draw). Zoomed out, smooth scaling is the better look.
    let dots_h = if page_w > 0.0 {
        preview_dots_w * page_h / page_w
    } else {
        0.0
    };
    let k = hires_factor(page_w, preview_dots_w, dots_h, zoom);
    let printer_dpi = use_context::<crate::PrinterDpi>().0;
    // A picture drawn at k times the resolution keeps text sharp when the canvas
    // magnifies it; it is rebuilt only when the label or that multiple changes.
    let hires = use_memo(use_reactive((&k,), move |(k,)| {
        if k <= 1 {
            return None;
        }
        // Capture mode counts a render as pending work until its frame is committed.
        #[cfg(not(feature = "desktop"))]
        let _pending = crate::capture::pending_through_frame();
        let ed = editor.read();
        let (resolved, _) = crate::resolve_for_view(&ed, printer_dpi()).ok()?;
        crate::preview::render_preview_png_scaled(&resolved, k)
            .ok()
            .map(|png| format!("data:image/png;base64,{}", BASE64.encode(&png)))
    }));
    let hires_src = hires();
    let crisp = hires_src.is_none() && image_is_magnified(page_w, preview_dots_w, zoom);
    let src = hires_src.or(src);
    let handle = HANDLE_SCREEN_PX / zoom;
    let border = 1.0 / zoom;
    let badge_px = 12.0 / zoom;
    let rotation_size = ROTATION_HANDLE_SCREEN_PX / zoom;
    let rotation_margin = -rotation_size / 2.0;
    let px_per_mm = mm_to_px(1.0) * zoom;
    let selected_indices = selection::SELECTION();
    // Keep the shell's primary signal and the canvas selection in step: an
    // external change (Layers, a menu) becomes a single selection; a delete or
    // undo removes stale indices instead of pointing at another element.
    use_effect(move || {
        let len = editor.read().document().elements.len();
        let external = selected();
        let current = selection::SELECTION.peek().clone();
        let mut next = current.clone();
        next.retain_valid(len);
        if next.primary() != external {
            match external {
                Some(index) if index < len => next.set_single(index),
                _ => next.clear(),
            }
        }
        if next != current {
            *selection::SELECTION.write() = next.clone();
        }
        let primary = next.primary();
        if primary != external {
            selected.set(primary);
        }
    });

    let overlays: Vec<Overlay> = if has_preview {
        let ed = editor.read();
        let drag_state = drag();
        let selection = selected_indices.clone();
        let total = ed.document().elements.len();
        ed.document()
            .elements
            .iter()
            .enumerate()
            .filter_map(|(index, element)| {
                let common = element.common();
                if common.hidden {
                    return None;
                }
                let frame = match &drag_state {
                    Some(state) => state.live_frame(index).unwrap_or(common.frame),
                    None => common.frame,
                };
                // The renderer swaps width and height for a quarter turn around
                // the same centre, so the selection box, handles, hit test and
                // marquee all use that physical footprint. While the rotation
                // handle is being dragged, the live quarter turn is previewed.
                let rotation = match &drag_state {
                    Some(state)
                        if matches!(state.mode, DragMode::Rotate)
                            && selection.primary() == Some(index) =>
                    {
                        state.rotation
                    }
                    _ => common.rotation,
                };
                let footprint =
                    geometry::footprint_of(frame, rotation, geometry::honors_rotation(element));
                let failure = preview_failures
                    .iter()
                    .find(|(fid, _)| *fid == common.id)
                    .map(|(_, reason)| reason.clone());
                Some(Overlay {
                    index,
                    id: common.id.clone(),
                    name: element_accessible_name(&ed, element, index, total, failure.as_deref()),
                    frame: FramePx::from_rect(footprint),
                    origin: common.frame,
                    selected: selection.contains(index),
                    primary: selection.primary() == Some(index),
                    locked: common.locked,
                    cursor: if common.locked { "default" } else { "move" },
                    failure,
                })
            })
            .collect()
    } else {
        Vec::new()
    };
    // The accessible list: one named entry per drawn element, built from the same
    // overlays and the same selection the picture uses, so it cannot disagree.
    let a11y_items: Vec<(usize, String, String, bool)> = overlays
        .iter()
        .map(|o| (o.index, o.id.clone(), o.name.clone(), o.selected))
        .collect();
    let item_indices: Vec<usize> = a11y_items.iter().map(|item| item.0).collect();
    let tab_stop = list_tab_stop(&item_indices, active_entry(), selected_indices.primary());
    let announcement = selection_announcement(
        selected_indices.len(),
        selected_indices
            .primary()
            .and_then(|p| overlays.iter().find(|o| o.index == p))
            .map(|o| o.name.as_str()),
    );
    let primary_can_rotate = selected_indices.is_single()
        && selected_indices
            .primary()
            .is_some_and(|index| overlays.iter().any(|o| o.index == index && !o.locked));
    let label_frame = FramePx {
        x: 0.0,
        y: 0.0,
        w: page_w,
        h: page_h,
    };
    let width_mm = px_to_mm(page_w);
    let length_mm = px_to_mm(page_h);
    let element_count = editor.read().document().elements.len();
    let aria = if has_preview {
        let selected_note = match selected_indices.len() {
            0 => String::new(),
            n => format!(", {n} selected"),
        };
        format!(
            "Label preview, {width_mm:.0} x {length_mm:.0} mm, {element_count} elements{selected_note}, {PREVIEW_DPI} dpi, zoom {} percent",
            (zoom * 100.0).round()
        )
    } else {
        "Label preview: cannot draw this label".to_string()
    };
    let ruler_size = rulers::RULER_SIZE_PX;
    let chrome = canvas_chrome(has_preview, settings.rulers);
    let show_rulers = chrome.show_rulers;
    let root_w = page_w * zoom + if show_rulers { ruler_size } else { 0.0 };
    let root_h = page_h * zoom + if show_rulers { ruler_size } else { 0.0 };
    let tick_x = rulers::ticks(width_mm, px_per_mm);
    let tick_y = rulers::ticks(length_mm, px_per_mm);
    let hover_x = ruler_hover()
        .and_then(|value| rulers::nearest_tick(&tick_x, value))
        .filter(|_| ruler_hover().is_some());
    let hover_y = ruler_hover_v()
        .and_then(|value| rulers::nearest_tick(&tick_y, value))
        .filter(|_| ruler_hover_v().is_some());
    let selection_count = selected_indices.len();
    let show_selection_bar = selection_count > 1;
    let guide_vertical: Vec<(f64, f64)> = guides
        .vertical_mm
        .iter()
        .copied()
        .zip(guides.vertical_px())
        .collect();
    let guide_horizontal: Vec<(f64, f64)> = guides
        .horizontal_mm
        .iter()
        .copied()
        .zip(guides.horizontal_px())
        .collect();
    // The visible grid overlay: a light line every grid_mm when the
    // grid is on. Drawn under the elements and guides.
    let grid_step_px = (settings.grid_mm > 0).then(|| mm_to_px(f64::from(settings.grid_mm)));
    let grid_vertical: Vec<f64> = grid_step_px
        .map(|step| {
            (0..)
                .map(|k| k as f64 * step)
                .take_while(|x| *x <= page_w + 0.5)
                .collect()
        })
        .unwrap_or_default();
    let grid_horizontal: Vec<f64> = grid_step_px
        .map(|step| {
            (0..)
                .map(|k| k as f64 * step)
                .take_while(|y| *y <= page_h + 0.5)
                .collect()
        })
        .unwrap_or_default();
    let preview_guide = guide_preview();
    let marquee_view = mark().map(|m| m.normalized());
    let multi_bounds = if selection_count > 1 {
        selected_indices.bounds(&editor.read().document().elements)
    } else {
        None
    };
    let root_style = if has_preview {
        format!("position:relative; width:{root_w}px; height:{root_h}px; margin:auto; flex:none;")
    } else {
        "position:relative; margin:auto; flex:none;".to_string()
    };
    // A deleted or replaced element must not leave a typing box pointing at an
    // id that is gone or is no longer text.
    use_effect(move || {
        let Some(id) = TEXT_EDIT() else {
            return;
        };
        let valid =
            editor.read().document().elements.iter().any(|element| {
                element.common().id == id && matches!(element, LabelElement::Text(_))
            });
        if !valid {
            *TEXT_EDIT.write() = None;
        }
    });
    let text_edit = TEXT_EDIT().and_then(|id| text_edit_index(&editor.read(), &id));
    // The quick tools hide while the element is being moved or resized, not on a
    // plain click: a press that never moves must not tear them down and rebuild them.
    let dragging = drag.read().as_ref().is_some_and(|state| state.moved);
    let quick_edit = if selection_count == 1 && !dragging && crate::actions::MENU().is_none() {
        selected_indices.primary()
    } else {
        None
    };

    rsx! {
        div {
            id: "reyin-canvas",
            class: if space() { "canvas-root panning" } else { "canvas-root" },
            style: "{root_style}",
            // The canvas is a real Tab stop (tabindex 0) and a named region, so
            // keyboard users reach it without clicking first.
            tabindex: CANVAS_TABINDEX,
            role: CANVAS_ROLE,
            "aria-roledescription": CANVAS_ROLEDESCRIPTION,
            "aria-label": "{aria}",
            onkeydown: move |e: KeyboardEvent| {
                if handle_canvas_key(&e, editor, selected, space, zoom, pointer) {
                    e.prevent_default();
                    e.stop_propagation();
                }
            },
            onkeyup: move |e: KeyboardEvent| {
                let key = e.key().to_string();
                if key == " " || key == "Spacebar" {
                    space.set(false);
                }
            },
            onblur: move |_| space.set(false),
            onwheel: move |e: WheelEvent| {
                let modifiers = e.modifiers();
                if !(modifiers.meta() || modifiers.ctrl()) {
                    return;
                }
                e.prevent_default();
                let delta = match e.data().delta() {
                    dioxus::html::geometry::WheelDelta::Pixels(pixels) => pixels.y,
                    dioxus::html::geometry::WheelDelta::Lines(lines) => lines.y * 16.0,
                    dioxus::html::geometry::WheelDelta::Pages(pages) => pages.y * 400.0,
                };
                if delta == 0.0 {
                    return;
                }
                let client = e.data().client_coordinates();
                set_zoom(
                    if delta < 0.0 { 1 } else { -1 },
                    zoom * 100.0,
                    Some((client.x, client.y)),
                );
            },
            // The canvas speaks through a list: every element is a named option that
            // Tab reaches while the canvas has focus, and the selection is announced
            // from a polite live region. Both are drawn from the selection above.
            div { class: "sr-only", role: "status", "aria-live": "polite", "aria-atomic": "true",
                "{announcement}"
            }
            if !a11y_items.is_empty() {
                ul {
                    class: "sr-only canvas-a11y-list",
                    role: "listbox",
                    "aria-label": "Label elements",
                    "aria-multiselectable": "true",
                    for (index, id, name, is_selected) in a11y_items.iter().cloned() {
                        li {
                            key: "{id}",
                            id: "{list_entry_id(index)}",
                            role: "option",
                            tabindex: if tab_stop == Some(index) { "0" } else { "-1" },
                            "aria-selected": if is_selected { "true" } else { "false" },
                            "aria-label": "{name}",
                            onfocus: move |_| active_entry.set(Some(index)),
                            onkeydown: {
                                let item_indices = item_indices.clone();
                                move |e: KeyboardEvent| {
                                    let modifiers = e.modifiers();
                                    let Some(action) = list_key(
                                        &item_indices,
                                        index,
                                        &e.key().to_string(),
                                        modifiers.meta() || modifiers.ctrl(),
                                        modifiers.shift(),
                                    ) else {
                                        return;
                                    };
                                    e.prevent_default();
                                    e.stop_propagation();
                                    let current = selection::SELECTION.peek().clone();
                                    let next = selection_after(&current, index, action);
                                    if next != current {
                                        publish_selection(selected, next);
                                    }
                                    if let ListKey::Move { to, .. } = action {
                                        active_entry.set(Some(to));
                                        focus_list_entry(to);
                                    }
                                }
                            },
                            "{name}"
                        }
                    }
                }
            }
            if show_rulers {
                div {
                    class: "canvas-ruler canvas-ruler-corner",
                    style: ruler_corner_style(ruler_size),
                }
                div {
                    class: "canvas-ruler canvas-ruler-h",
                    style: ruler_h_style(ruler_size, page_w * zoom),
                    onmousemove: move |e: MouseEvent| {
                        ruler_hover.set(Some(e.data().element_coordinates().x));
                    },
                    onmouseleave: move |_| ruler_hover.set(None),
                    for (index, tick) in tick_x.iter().enumerate() {
                        div {
                            key: "h-{tick.mm}",
                            class: if Some(index) == hover_x { "ruler-tick active" } else if tick.major { "ruler-tick major" } else { "ruler-tick" },
                            style: "position:absolute; left:{tick.pos_px}px; bottom:0;",
                        }
                        if let Some(label) = &tick.label {
                            span {
                                class: "ruler-label{tick.edge.class()}",
                                style: "position:absolute; left:{tick.pos_px}px; top:2px;",
                                "{label}"
                            }
                        }
                    }
                }
            }
            div {
                class: "canvas-body",
                if show_rulers {
                    div {
                        class: "canvas-ruler canvas-ruler-v",
                        style: ruler_v_style(ruler_size, page_h * zoom),
                        onmousemove: move |e: MouseEvent| {
                            ruler_hover_v.set(Some(e.data().element_coordinates().y));
                        },
                        onmouseleave: move |_| ruler_hover_v.set(None),
                        for (index, tick) in tick_y.iter().enumerate() {
                            div {
                                key: "v-{tick.mm}",
                                class: if Some(index) == hover_y { "ruler-tick active" } else if tick.major { "ruler-tick major" } else { "ruler-tick" },
                                style: "position:absolute; top:{tick.pos_px}px; right:0;",
                            }
                            if let Some(label) = &tick.label {
                                span {
                                    class: "ruler-label vertical{tick.edge.class()}",
                                    style: "position:absolute; top:{tick.pos_px}px; left:4px;",
                                    "{label}"
                                }
                            }
                        }
                    }
                }
                div {
                    class: "canvas-frame",
                        style: "width:{page_w * zoom}px; height:{page_h * zoom}px; flex:none; position:relative;",
                        if !preview_note.is_empty() && has_preview {
                            p { class: "preview-note", role: "status", "{preview_note}" }
                        }
                        if paper_warn && has_preview {
                            p { class: "paper-note warn", role: "status", "{crate::paper_picker::LOW_CONTRAST_WARNING}" }
                        } else if paper_named && has_preview {
                            p { class: "paper-note", "{crate::paper_picker::preview_note(&paper_style)}" }
                        }
                        div {
                            class: "canvas",
                            "data-testid": "canvas",
                            style: if has_preview { format!("position:relative; width:{page_w}px; height:{page_h}px; background:{paper_bg}; user-select:none; transform:scale({zoom}); transform-origin:0 0;") } else { "position:relative; user-select:none;".to_string() },
                            onpointerdown: move |e: PointerEvent| {
                                active_pointer.set(pointer_after_press(e.data().pointer_id()));
                                focus_canvas();
                                let is_middle = e.trigger_button() == Some(dioxus::html::input_data::MouseButton::Auxiliary);
                                if is_middle || space() {
                                    let client = e.data().client_coordinates();
                                    let page = e.data().page_coordinates();
                                    drag.set(Some(DragState {
                                        mode: DragMode::Pan,
                                        start_page: (page.x, page.y),
                                        start_client: (client.x, client.y),
                                        start_local: (0.0, 0.0),
                                        origin_frames: Vec::new(),
                                        live_frames: Vec::new(),
                                        rotation: Rotation::R0,
                                        guide_px: 0.0,
                                        moved: false,
                                    }));
                                    e.prevent_default();
                                    return;
                                }
                                if e.trigger_button() != Some(dioxus::html::input_data::MouseButton::Primary) {
                                    return;
                                }
                                let shift = e.modifiers().shift();
                                if !shift {
                                    publish_selection(selected, Selection::default());
                                }
                                let p = e.data().element_coordinates();
                                let page = e.data().page_coordinates();
                                let client = e.data().client_coordinates();
                                mark.set(Some(Marquee::new(p.x, p.y, p.x, p.y)));
                                drag.set(Some(DragState {
                                    mode: DragMode::Marquee { additive: shift },
                                    start_page: (page.x, page.y),
                                    start_client: (client.x, client.y),
                                    start_local: (p.x, p.y),
                                    origin_frames: Vec::new(),
                                    live_frames: Vec::new(),
                                    rotation: Rotation::R0,
                                    guide_px: 0.0,
                                    moved: false,
                                }));
                                e.prevent_default();
                            },
                            onpointermove: move |e: PointerEvent| {
                                if pointer_is_foreign(active_pointer(), e.data().pointer_id()) {
                                    return;
                                }
                                let client = e.data().client_coordinates();
                                pointer.set(Some((client.x, client.y)));
                                let Some(mut state) = drag() else {
                                    return;
                                };
                                let page = e.data().page_coordinates();
                                let dx = (page.x - state.start_page.0) / (zoom * ui_scale);
                                let dy = (page.y - state.start_page.1) / (zoom * ui_scale);
                                if !state.moved && (dx.abs() > DRAG_START_PX || dy.abs() > DRAG_START_PX) {
                                    state.moved = true;
                                }
                                let mode = state.mode.clone();
                                match mode {
                                    DragMode::Move | DragMode::Resize(_) => {
                                        if !state.moved {
                                            return;
                                        }
                                        let alt = e.modifiers().alt();
                                        // Snapping targets are the physical footprints of
                                        // the other elements (rotated elements included).
                                        let targets: Vec<FramePx> = editor
                                            .read()
                                            .document()
                                            .elements
                                            .iter()
                                            .enumerate()
                                            .filter(|(index, element)| {
                                                !element.common().hidden
                                                    && !state
                                                        .origin_frames
                                                        .iter()
                                                        .any(|(i, _, _)| i == index)
                                            })
                                            .map(|(_, element)| geometry::footprint_px(element))
                                            .collect();
                                        // The snap radius is 4 screen pixels at any zoom.
                                        let threshold = snap::SNAP_THRESHOLD_PX / zoom;
                                        let guides_out = match mode {
                                            DragMode::Move => {
                                                let moving = state
                                                    .origin_frames
                                                    .iter()
                                                    .map(|(_, _, footprint)| *footprint)
                                                    .reduce(FramePx::union)
                                                    .unwrap_or(label_frame);
                                                let offset = snap::snap_frame_at(
                                                    moving.shifted(dx, dy),
                                                    &targets,
                                                    label_frame,
                                                    &settings,
                                                    &guides,
                                                    alt,
                                                    threshold,
                                                );
                                                let total_dx = dx + offset.dx;
                                                let total_dy = dy + offset.dy;
                                                state.live_frames = state
                                                    .origin_frames
                                                    .iter()
                                                    .map(|(index, frame, _)| {
                                                        (
                                                            *index,
                                                            move_frame(
                                                                *frame, total_dx, total_dy,
                                                            ),
                                                        )
                                                    })
                                                    .collect();
                                                // The margin is a wall: the moving set stops there.
                                                crate::safe_area::slide_together(
                                                    editor.read().document(),
                                                    &mut state.live_frames,
                                                );
                                                offset.guides
                                            }
                                            DragMode::Resize(handle) => {
                                                // Map the physical handle and pointer delta
                                                // back through the element's quarter turn.
                                                let model_handle = geometry::model_handle(
                                                    handle,
                                                    state.rotation,
                                                );
                                                let (model_dx, model_dy) = geometry::model_delta(
                                                    dx,
                                                    dy,
                                                    state.rotation,
                                                );
                                                let Some((index, origin, _)) =
                                                    state.origin_frames.first().copied()
                                                else {
                                                    return;
                                                };
                                                let mut frame = resize_frame(
                                                    origin,
                                                    model_handle,
                                                    model_dx,
                                                    model_dy,
                                                );
                                                // Resize snapping is defined for unrotated
                                                // elements; rotated resize snaps the model
                                                // edges, which would be the wrong screen edge.
                                                if state.rotation == Rotation::R0 {
                                                    frame = snap::snap_resize(
                                                        FramePx::from_rect(frame),
                                                        handle,
                                                        &targets,
                                                        label_frame,
                                                        &settings,
                                                        &guides,
                                                        alt,
                                                        threshold,
                                                    )
                                                    .to_rect();
                                                }
                                                // A resize stops at the margin too.
                                                if let Some(element) =
                                                    editor.read().document().elements.get(index)
                                                {
                                                    frame = crate::safe_area::clip_frame(
                                                        editor.read().document(),
                                                        element,
                                                        frame,
                                                    );
                                                }
                                                state.live_frames = vec![(index, frame)];
                                                Vec::new()
                                            }
                                            _ => Vec::new(),
                                        };
                                        snap_guides.set(guides_out);
                                    }
                                    DragMode::Rotate => {
                                        // A rotation only starts after the drag threshold
                                        // so a click on the handle commits nothing.
                                        if state.moved {
                                            state.rotation = geometry::rotation_for_drag(
                                                client.x - state.start_client.0,
                                                client.y - state.start_client.1,
                                            );
                                        }
                                    }
                                    DragMode::Marquee { .. } => {
                                        let current = (
                                            state.start_local.0 + dx,
                                            state.start_local.1 + dy,
                                        );
                                        mark.set(Some(Marquee::new(
                                            state.start_local.0,
                                            state.start_local.1,
                                            current.0,
                                            current.1,
                                        )));
                                    }
                                    DragMode::Pan => {
                                        let dx_client = client.x - state.start_client.0;
                                        let dy_client = client.y - state.start_client.1;
                                        scroll_workspace(dx_client, dy_client, ui_scale);
                                        state.start_client = (client.x, client.y);
                                    }
                                    DragMode::Guide { axis, .. } => {
                                        let position = match axis {
                                            snap::Axis::X => state.start_local.0 + dx,
                                            snap::Axis::Y => state.start_local.1 + dy,
                                        };
                                        state.guide_px = position;
                                        guide_preview.set(Some(position));
                                    }
                                }
                                drag.set(Some(state));
                            },
                            onpointerup: move |e: PointerEvent| {
                                if pointer_is_foreign(active_pointer(), e.data().pointer_id()) {
                                    return;
                                }
                                active_pointer
                                    .set(pointer_after_end(active_pointer(), e.data().pointer_id()));
                                let Some(state) = drag() else {
                                    return;
                                };
                                match state.mode {
                                    DragMode::Move | DragMode::Resize(_) => {
                                        let mut ed = editor.write();
                                        for (index, live) in state.changed_frames() {
                                            let _ = ed.set_frame(index, live);
                                        }
                                        drop(ed);
                                    }
                                    DragMode::Rotate => {
                                        // Commit only a real rotation drag; a click on
                                        // the handle must not create an undo step.
                                        if state.moved
                                            && let Some(index) = selection::SELECTION.peek().primary()
                                            && let Err(why) = crate::actions::canvas::turn(
                                                &mut editor.write(),
                                                index,
                                                state.rotation,
                                            )
                                        {
                                            crate::ui::toast::push(
                                                crate::ui::toast::ToastKind::Warning,
                                                why,
                                            );
                                        }
                                    }
                                    DragMode::Marquee { additive } => {
                                        if let Some(mark_value) = mark()
                                            && mark_value.is_drag()
                                        {
                                            let chosen = mark_value
                                                .selected(&editor.read().document().elements);
                                            let mut next = if additive {
                                                selection::SELECTION.peek().clone()
                                            } else {
                                                Selection::default()
                                            };
                                            for index in chosen {
                                                next.add(index);
                                            }
                                            publish_selection(selected, next);
                                        }
                                    }
                                    DragMode::Guide { axis, existing_mm } => {
                                        let mm = px_to_mm(state.guide_px);
                                        let mut next = snap::GUIDES.peek().clone();
                                        next.move_nearest(axis, existing_mm, mm);
                                        *snap::GUIDES.write() = next;
                                    }
                                    DragMode::Pan => {}
                                }
                                snap_guides.set(Vec::new());
                                guide_preview.set(None);
                                mark.set(None);
                                drag.set(None);
                            },
                            onmouseleave: move |_| {
                                active_pointer.set(None);
                                let Some(state) = drag() else {
                                    return;
                                };
                                match state.mode {
                                    DragMode::Move | DragMode::Resize(_) => {
                                        let mut ed = editor.write();
                                        for (index, live) in state.changed_frames() {
                                            let _ = ed.set_frame(index, live);
                                        }
                                        drop(ed);
                                    }
                                    _ => {}
                                }
                                snap_guides.set(Vec::new());
                                guide_preview.set(None);
                                mark.set(None);
                                drag.set(None);
                            },
                            // The system took the touch (a gesture, an alert): end the drag the way
                            // leaving the canvas does.
                            onpointercancel: move |e: PointerEvent| {
                                if pointer_is_foreign(active_pointer(), e.data().pointer_id()) {
                                    return;
                                }
                                active_pointer
                                    .set(pointer_after_end(active_pointer(), e.data().pointer_id()));
                                let Some(state) = drag() else {
                                    return;
                                };
                                match state.mode {
                                    DragMode::Move | DragMode::Resize(_) => {
                                        let mut ed = editor.write();
                                        for (index, live) in state.changed_frames() {
                                            let _ = ed.set_frame(index, live);
                                        }
                                        drop(ed);
                                    }
                                    _ => {}
                                }
                                snap_guides.set(Vec::new());
                                guide_preview.set(None);
                                mark.set(None);
                                drag.set(None);
                            },
                            oncontextmenu: move |e: MouseEvent| {
                                e.prevent_default();
                                e.stop_propagation();
                                let p = e.data().client_coordinates();
                                *crate::actions::MENU.write() = Some(crate::actions::MenuState {
                                    x: p.x / ui_scale,
                                    y: p.y / ui_scale,
                                    target: None,
                                });
                            },
                            match src {
                                Some(source) => rsx! {
                                    img { src: source, alt: "label preview", style: if crisp { "position:absolute; inset:0; width:100%; height:100%; user-select:none; image-rendering:pixelated; {ink_css}" } else { "position:absolute; inset:0; width:100%; height:100%; user-select:none; {ink_css}" }, draggable: false }
                                },
                                None => rsx! {
                                    p { class: "preview-error", "Can't draw this label: {preview_err}" }
                                },
                            }
                            if settings.grid_mm > 0 {
                                for x in grid_vertical {
                                    div { class: "canvas-grid vertical", style: "position:absolute; left:{x}px; top:0; width:{border}px; height:{page_h}px; pointer-events:none;" }
                                }
                                for y in grid_horizontal {
                                    div { class: "canvas-grid horizontal", style: "position:absolute; top:{y}px; left:0; height:{border}px; width:{page_w}px; pointer-events:none;" }
                                }
                            }
                            for Overlay { index, id, frame, origin, selected: is_selected, primary, locked, cursor, failure, .. } in overlays {
                                div {
                                    key: "{id}",
                                    class: if is_selected && primary { "canvas-element selected primary" } else if is_selected { "canvas-element selected" } else { "canvas-element" },
                                    style: "position:absolute; left:{frame.x}px; top:{frame.y}px; width:{frame.w}px; height:{frame.h}px; border:{border}px solid; cursor:{cursor};",
                                    onpointerdown: move |e: PointerEvent| {
                                        e.stop_propagation();
                                        active_pointer.set(pointer_after_press(e.data().pointer_id()));
                                        focus_canvas();
                                        let is_middle = e.trigger_button() == Some(dioxus::html::input_data::MouseButton::Auxiliary);
                                        let page = e.data().page_coordinates();
                                        let client = e.data().client_coordinates();
                                        if is_middle || space() {
                                            drag.set(Some(DragState {
                                                mode: DragMode::Pan,
                                                start_page: (page.x, page.y),
                                                start_client: (client.x, client.y),
                                                start_local: (0.0, 0.0),
                                                origin_frames: Vec::new(),
                                                live_frames: Vec::new(),
                                                rotation: Rotation::R0,
                                                guide_px: 0.0,
                                                moved: false,
                                            }));
                                            e.prevent_default();
                                            return;
                                        }
                                        if e.trigger_button() != Some(dioxus::html::input_data::MouseButton::Primary) {
                                            return;
                                        }
                                        let current = selection::SELECTION.peek().clone();
                                        let mut next = current.clone();
                                        let shift = e.modifiers().shift();
                                        if shift {
                                            next.toggle(index);
                                        } else if !next.contains(index) {
                                            next.set_single(index);
                                        } else {
                                            next.set_primary(index);
                                        }
                                        publish_selection(selected, next.clone());
                                        // Shift-clicking a member removes it; that is a
                                        // selection edit, not the start of a move drag.
                                        if locked || (shift && !next.contains(index)) {
                                            return;
                                        }
                                        let indices = next.indices();
                                        let frames: Vec<(usize, Rect, FramePx)> = editor
                                            .read()
                                            .document()
                                            .elements
                                            .iter()
                                            .enumerate()
                                            .filter(|(i, element)| {
                                                indices.contains(i)
                                                    && !element.common().hidden
                                                    && !element.common().locked
                                            })
                                            .map(|(i, element)| {
                                                (
                                                    i,
                                                    element.common().frame,
                                                    geometry::footprint_px(element),
                                                )
                                            })
                                            .collect();
                                        drag.set(Some(DragState {
                                            mode: DragMode::Move,
                                            start_page: (page.x, page.y),
                                            start_client: (client.x, client.y),
                                            start_local: (0.0, 0.0),
                                            origin_frames: frames.clone(),
                                            live_frames: frames
                                                .iter()
                                                .map(|(i, frame, _)| (*i, *frame))
                                                .collect(),
                                            rotation: Rotation::R0,
                                            guide_px: 0.0,
                                            moved: false,
                                        }));
                                        e.prevent_default();
                                    },
                                    onclick: move |e: MouseEvent| e.stop_propagation(),
                                    // Double-click: type into text in place, or open
                                    // the Inspector at the content section of anything
                                    // else. Single click and dragging are untouched.
                                    ondoubleclick: move |e: MouseEvent| {
                                        e.prevent_default();
                                        e.stop_propagation();
                                        let action = double_click_for(&editor.read(), index);
                                        match action {
                                            Some(DoubleClick::EditValue { index, key }) => {
                                                publish_selection(selected, Selection::single(index));
                                                crate::variables::show_value(&key);
                                            }
                                            Some(DoubleClick::EditText(index)) => {
                                                let id = editor
                                                    .read()
                                                    .document()
                                                    .elements
                                                    .get(index)
                                                    .map(|element| element.common().id.clone());
                                                if let Some(id) = id {
                                                    publish_selection(selected, Selection::single(index));
                                                    *TEXT_EDIT.write() = Some(id);
                                                }
                                            }
                                            Some(DoubleClick::ShowContent { index, fold }) => {
                                                publish_selection(selected, Selection::single(index));
                                                crate::reveal_element_properties(fold);
                                            }
                                            None => {}
                                        }
                                    },
                                    oncontextmenu: move |e: MouseEvent| {
                                        e.stop_propagation();
                                        e.prevent_default();
                                        let current = selection::SELECTION.peek().clone();
                                        let mut next = current;
                                        if !next.contains(index) {
                                            next.set_single(index);
                                        } else {
                                            next.set_primary(index);
                                        }
                                        publish_selection(selected, next);
                                        let p = e.data().client_coordinates();
                                        *crate::actions::MENU.write() = Some(crate::actions::MenuState {
                                            x: p.x / ui_scale,
                                            y: p.y / ui_scale,
                                            target: Some(index),
                                        });
                                    },
                                    if let Some(reason) = failure {
                                        div {
                                            class: "canvas-element-error",
                                            role: "alert",
                                            title: "{reason}",
                                            style: "position:absolute; left:0; top:100%; min-width:{badge_px * 14.0}px; max-width:{badge_px * 22.0}px; margin-top:{border}px; padding:{badge_px * 0.4}px; font-size:{badge_px}px; line-height:1.3; background:var(--surface-panel); color:var(--status-danger); border:{border}px solid var(--status-danger); border-radius:{badge_px * 0.4}px; z-index:5; cursor:default;",
                                            onmousedown: move |e: MouseEvent| e.stop_propagation(),
                                            onpointerdown: move |e: PointerEvent| e.stop_propagation(),
                                            ondoubleclick: move |e: MouseEvent| e.stop_propagation(),
                                            span { "Can't draw this: {reason} " }
                                            button {
                                                r#type: "button",
                                                class: "tool",
                                                style: "font-size:{badge_px}px; padding:{badge_px * 0.2}px {badge_px * 0.6}px;",
                                                onclick: move |e: MouseEvent| {
                                                    e.stop_propagation();
                                                    let result = crate::fit::fit_to_label(&mut editor.write(), index);
                                                    if let Err(why) = result {
                                                        crate::ui::toast::push(crate::ui::toast::ToastKind::Warning, why);
                                                    }
                                                },
                                                "Fit to label"
                                            }
                                        }
                                    }
                                    if is_selected && primary && !locked {
                                        for h in HANDLES {
                                            div {
                                                key: "{h:?}",
                                                class: "canvas-handle",
                                                style: "position:absolute; width:{handle}px; height:{handle}px; {handle_style(h, handle / 2.0)}",
                                                ondoubleclick: move |e: MouseEvent| e.stop_propagation(),
                                                onpointerdown: move |e: PointerEvent| {
                                                    e.stop_propagation();
                                                    e.prevent_default();
                                                    active_pointer.set(pointer_after_press(e.data().pointer_id()));
                                                    focus_canvas();
                                                    if e.trigger_button() != Some(dioxus::html::input_data::MouseButton::Primary) {
                                                        return;
                                                    }
                                                    let page = e.data().page_coordinates();
                                                    let client = e.data().client_coordinates();
                                                    drag.set(Some(DragState {
                                                        mode: DragMode::Resize(h),
                                                        start_page: (page.x, page.y),
                                                        start_client: (client.x, client.y),
                                                        start_local: (0.0, 0.0),
                                                        origin_frames: vec![(index, origin, frame)],
                                                        live_frames: vec![(index, origin)],
                                                        rotation: crate::actions::canvas::rotation_of(&editor.read(), index).unwrap_or(Rotation::R0),
                                                        guide_px: 0.0,
                                                        moved: false,
                                                    }));
                                                },
                                            }
                                        }
                                    }
                                    if is_selected && primary && primary_can_rotate {
                                        div {
                                            class: "canvas-rotate",
                                            title: "Rotate in 90 degree steps (the label model stores quarter turns only)",
                                            style: "position:absolute; left:50%; top:{rotation_handle_top(frame.y, frame.h, page_h, zoom)}px; margin-left:{rotation_margin}px; width:{rotation_size}px; height:{rotation_size}px; cursor:grab;",
                                            ondoubleclick: move |e: MouseEvent| e.stop_propagation(),
                                            onpointerdown: move |e: PointerEvent| {
                                                e.stop_propagation();
                                                e.prevent_default();
                                                active_pointer.set(pointer_after_press(e.data().pointer_id()));
                                                focus_canvas();
                                                if e.trigger_button() != Some(dioxus::html::input_data::MouseButton::Primary) {
                                                    return;
                                                }
                                                let page = e.data().page_coordinates();
                                                let client = e.data().client_coordinates();
                                                drag.set(Some(DragState {
                                                    mode: DragMode::Rotate,
                                                    start_page: (page.x, page.y),
                                                    start_client: (client.x, client.y),
                                                    start_local: (0.0, 0.0),
                                                    origin_frames: vec![(index, origin, frame)],
                                                    live_frames: vec![(index, origin)],
                                                    rotation: crate::actions::canvas::rotation_of(&editor.read(), index).unwrap_or(Rotation::R0),
                                                    guide_px: 0.0,
                                                    moved: false,
                                                }));
                                            },
                                        }
                                    }
                                    if is_selected && locked {
                                        span { class: "canvas-lock", title: "Locked: unlock it in Layers to move it",
                                            ondoubleclick: move |e: MouseEvent| e.stop_propagation(),
                                            crate::ui::icons::Lock {}
                                        }
                                    }
                                    if text_edit == Some(index) {
                                        CanvasTextEditor {
                                            editor,
                                            index,
                                            printer_dpi: printer_dpi(), zoom,
                                        }
                                    } else if quick_edit == Some(index) {
                                        quick_edit::QuickEditor { editor, index, printer_dpi: printer_dpi(), zoom }
                                    }
                                }
                            }
                            if let Some(b) = multi_bounds {
                                div {
                                    class: "canvas-multibox",
                                    style: "position:absolute; left:{b.x}px; top:{b.y}px; width:{b.w}px; height:{b.h}px; border:{border}px dashed var(--canvas-selection); pointer-events:none;",
                                }
                            }
                            for guide in snap_guides() {
                                if matches!(guide.axis, snap::Axis::X) {
                                    div {
                                        class: "canvas-snap-guide vertical",
                                        style: "position:absolute; left:{guide.pos_px}px; top:0; width:{border}px; height:{page_h}px;",
                                    }
                                } else {
                                    div {
                                        class: "canvas-snap-guide horizontal",
                                        style: "position:absolute; top:{guide.pos_px}px; left:0; height:{border}px; width:{page_w}px;",
                                    }
                                }
                            }
                            if settings.guides {
                            for (mm, position) in guide_vertical {
                                div {
                                    class: "canvas-guide vertical",
                                    style: "position:absolute; left:{position}px; top:0; width:{border}px; height:{page_h}px; cursor:ew-resize;",
                                    onpointerdown: move |e: PointerEvent| {
                                        e.stop_propagation();
                                        e.prevent_default();
                                        active_pointer.set(pointer_after_press(e.data().pointer_id()));
                                        focus_canvas();
                                        let page = e.data().page_coordinates();
                                        let client = e.data().client_coordinates();
                                        drag.set(Some(DragState {
                                            mode: DragMode::Guide { axis: snap::Axis::X, existing_mm: mm },
                                            start_page: (page.x, page.y),
                                            start_client: (client.x, client.y),
                                            start_local: (position, 0.0),
                                            origin_frames: Vec::new(),
                                            live_frames: Vec::new(),
                                            rotation: Rotation::R0,
                                            guide_px: position,
                                            moved: false,
                                        }));
                                    },
                                    oncontextmenu: move |e: MouseEvent| {
                                        e.stop_propagation();
                                        e.prevent_default();
                                        let mut next = snap::GUIDES.peek().clone();
                                        next.remove_nearest(snap::Axis::X, mm);
                                        *snap::GUIDES.write() = next;
                                    },
                                }
                            }
                            for (mm, position) in guide_horizontal {
                                div {
                                    class: "canvas-guide horizontal",
                                    style: "position:absolute; top:{position}px; left:0; height:{border}px; width:{page_w}px; cursor:ns-resize;",
                                    onpointerdown: move |e: PointerEvent| {
                                        e.stop_propagation();
                                        e.prevent_default();
                                        active_pointer.set(pointer_after_press(e.data().pointer_id()));
                                        focus_canvas();
                                        let page = e.data().page_coordinates();
                                        let client = e.data().client_coordinates();
                                        drag.set(Some(DragState {
                                            mode: DragMode::Guide { axis: snap::Axis::Y, existing_mm: mm },
                                            start_page: (page.x, page.y),
                                            start_client: (client.x, client.y),
                                            start_local: (0.0, position),
                                            origin_frames: Vec::new(),
                                            live_frames: Vec::new(),
                                            rotation: Rotation::R0,
                                            guide_px: position,
                                            moved: false,
                                        }));
                                    },
                                    oncontextmenu: move |e: MouseEvent| {
                                        e.stop_propagation();
                                        e.prevent_default();
                                        let mut next = snap::GUIDES.peek().clone();
                                        next.remove_nearest(snap::Axis::Y, mm);
                                        *snap::GUIDES.write() = next;
                                    },
                                }
                            }
                            }
                            if let Some(preview) = preview_guide {
                                if let Some(state) = drag() {
                                    if let DragMode::Guide { axis, .. } = state.mode {
                                        if matches!(axis, snap::Axis::X) {
                                            div {
                                                class: "canvas-guide vertical",
                                                style: "position:absolute; left:{preview}px; top:0; width:{border}px; height:{page_h}px;",
                                            }
                                        } else {
                                            div {
                                                class: "canvas-guide horizontal",
                                                style: "position:absolute; top:{preview}px; left:0; height:{border}px; width:{page_w}px;",
                                            }
                                        }
                                    }
                                }
                            }
                            if let Some(m) = marquee_view {
                                div {
                                    class: "canvas-marquee",
                                    style: "position:absolute; left:{m.x}px; top:{m.y}px; width:{m.w}px; height:{m.h}px;",
                                }
                            }
                        }
                    }
                }
            if show_selection_bar {
                div {
                    class: "canvas-selection-bar",
                    role: "toolbar",
                    "aria-label": "Selection actions",
                    span { class: "selection-count", "{selection_count} elements selected" }
                    for (label, align) in [
                        ("Left", crate::actions::canvas::Align::Left),
                        ("Centre", crate::actions::canvas::Align::Centre),
                        ("Right", crate::actions::canvas::Align::Right),
                        ("Top", crate::actions::canvas::Align::Top),
                        ("Middle", crate::actions::canvas::Align::Middle),
                        ("Bottom", crate::actions::canvas::Align::Bottom),
                    ] {
                        button {
                            r#type: "button",
                            class: "tool",
                            onclick: move |_| {
                                let indices = selection::SELECTION.peek().indices();
                                crate::actions::canvas::align_selection(&mut editor.write(), &indices, align);
                            },
                            "{label}"
                        }
                    }
                    button {
                        r#type: "button",
                        class: "tool",
                        disabled: selection_count < 3,
                        onclick: move |_| {
                            let indices = selection::SELECTION.peek().indices();
                            crate::actions::canvas::distribute_selection(&mut editor.write(), &indices, crate::actions::canvas::Distribute::Horizontal);
                        },
                        "Distribute H"
                    }
                    button {
                        r#type: "button",
                        class: "tool",
                        disabled: selection_count < 3,
                        onclick: move |_| {
                            let indices = selection::SELECTION.peek().indices();
                            crate::actions::canvas::distribute_selection(&mut editor.write(), &indices, crate::actions::canvas::Distribute::Vertical);
                        },
                        "Distribute V"
                    }
                    button {
                        r#type: "button",
                        class: "tool",
                        onclick: move |_| {
                            let indices = selection::SELECTION.peek().indices();
                            crate::actions::canvas::delete_selection(&mut editor.write(), &indices);
                            publish_selection(selected, Selection::default());
                        },
                        "Delete"
                    }
                }
            }
        }
    }
}

/// Draw the label once per change; shared by the canvas and the inspector.
pub fn use_preview(editor: Signal<Editor>) -> Memo<PreviewView> {
    let printer_dpi = use_context::<crate::PrinterDpi>().0;
    use_memo(move || {
        // Capture mode counts a render as pending work until its frame is committed.
        #[cfg(not(feature = "desktop"))]
        let _pending = crate::capture::pending_through_frame();
        let ed = editor.read();
        match crate::resolve_for_view(&ed, printer_dpi()) {
            Ok((r, note)) => match render_preview(&r) {
                Ok(p) => PreviewView {
                    src: Some(format!("data:image/png;base64,{}", BASE64.encode(&p.png))),
                    // The picture has one pixel per dot at the label's resolution; the
                    // canvas works in 203 dpi pixels, so scale the picture to match.
                    w: p.page_width * f64::from(PREVIEW_DPI) / f64::from(p.dpi.x),
                    h: p.page_height * f64::from(PREVIEW_DPI) / f64::from(p.dpi.y),
                    dots_w: p.page_width,
                    err: String::new(),
                    note,
                    failures: Vec::new(),
                    warnings: p.warnings,
                },
                Err(e) => {
                    // One bad element must not blank the label: draw the rest.
                    let failing = crate::fit::failing_elements(&r);
                    if failing.is_empty() {
                        return PreviewView::failed(e);
                    }
                    match render_preview(&crate::fit::without_failing(&r, &failing)) {
                        Ok(p) => PreviewView {
                            src: Some(format!("data:image/png;base64,{}", BASE64.encode(&p.png))),
                            w: p.page_width * f64::from(PREVIEW_DPI) / f64::from(p.dpi.x),
                            h: p.page_height * f64::from(PREVIEW_DPI) / f64::from(p.dpi.y),
                            dots_w: p.page_width,
                            err: String::new(),
                            note,
                            failures: failing,
                            warnings: p.warnings,
                        },
                        Err(_) => PreviewView::failed(e),
                    }
                }
            },
            Err(e) => PreviewView::failed(e),
        }
    })
}

/// The pointer (mouse, finger or pen) that owns the drag in progress. A move or an end from any
/// other pointer is foreign and ignored; with no drag in progress nothing is foreign.
fn pointer_is_foreign(active: Option<i32>, id: i32) -> bool {
    active.is_some_and(|owner| owner != id)
}

/// The owner after a press by `id`: a new press always takes over, so an end that was lost
/// (the system took the touch) never leaves the canvas blocked.
fn pointer_after_press(id: i32) -> Option<i32> {
    Some(id)
}

/// The owner after an end or cancel by `id`: none, unless `id` is foreign, which changes nothing.
fn pointer_after_end(active: Option<i32>, id: i32) -> Option<i32> {
    if pointer_is_foreign(active, id) {
        active
    } else {
        None
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn the_pressing_pointer_owns_the_drag_and_another_pointer_is_ignored() {
        let owner = pointer_after_press(7);
        assert_eq!(owner, Some(7));
        assert!(!pointer_is_foreign(owner, 7));
        // A second finger neither moves nor ends the drag.
        assert!(pointer_is_foreign(owner, 8));
        assert_eq!(pointer_after_end(owner, 8), Some(7));
        // With no drag in progress no pointer is foreign.
        assert!(!pointer_is_foreign(None, 8));
    }

    #[test]
    fn the_end_or_cancel_of_the_owner_frees_the_canvas() {
        // `onpointerup` and `onpointercancel` both use the same rule.
        assert_eq!(pointer_after_end(Some(7), 7), None);
        assert_eq!(pointer_after_end(None, 7), None);
    }

    #[test]
    fn a_new_press_takes_over_from_a_lost_end() {
        // The first touch never ended (the system took it); the next press owns the drag.
        let stuck = pointer_after_press(7);
        assert!(pointer_is_foreign(stuck, 9));
        let next = pointer_after_press(9);
        assert_eq!(next, Some(9));
        assert!(pointer_is_foreign(next, 7));
    }

    #[test]
    fn the_rulers_stick_to_the_scroll_edge_and_sit_above_the_label() {
        // The label surface is a positioned layer with no z-index; both rulers
        // carry one, the top ruler above the left one.
        let top = ruler_h_style(24.0, 800.0);
        let corner = ruler_corner_style(24.0);
        let left = ruler_v_style(24.0, 600.0);
        assert!(top.contains("position:sticky; top:calc(-1 * var(--space-5)); z-index:9;"));
        assert!(
            left.contains("position:sticky; left:calc(-1 * var(--space-5)); top:0; z-index:8;")
        );
        // The inset cancels the scroll area's padding, so a ruler sits on its edge
        // and the label cannot scroll through a gap above or beside it.
        let css = include_str!("styles/canvas.css");
        let workspace = css
            .lines()
            .find(|line| line.starts_with(".workspace {"))
            .expect("the workspace rule");
        assert!(workspace.contains("padding:var(--space-5)"));
        // The corner covers both rulers, so it is above the top one, and it takes no room.
        assert!(corner.contains("position:sticky; top:calc(-1 * var(--space-5)); left:calc(-1 * var(--space-5)); z-index:10;"));
        assert!(corner.contains("margin-bottom:-24px;"));
        // Nothing in the canvas style sheet gives the label surface a z-index of its
        // own, so the rulers stay above it.
        let frame_rules: Vec<&str> = css
            .lines()
            .filter(|line| line.starts_with(".canvas-frame") || line.starts_with(".canvas {"))
            .collect();
        assert!(!frame_rules.is_empty());
        assert!(frame_rules.iter().all(|line| !line.contains("z-index")));
    }

    /// The quick controls, the text palette and the text-editor layer that holds it
    /// use one layer token, above the sticky rulers (z-index 8 to 10).
    #[test]
    fn popovers_use_one_layer_above_the_rulers() {
        let css = include_str!("styles/canvas.css");
        for selector in [
            ".canvas-quick-editor {",
            ".canvas-text-palette {",
            ".canvas-text-editor {",
        ] {
            let start = css.find(selector).expect("the popover rule");
            let rule = &css[start..start + css[start..].find('}').expect("end of rule")];
            assert!(
                rule.contains("z-index: var(--z-popover)")
                    || rule.contains("z-index:var(--z-popover)"),
                "{selector} uses the popover layer token"
            );
        }
        let tokens = include_str!("styles/tokens.css");
        let line = tokens
            .lines()
            .find(|line| line.trim_start().starts_with("--z-popover:"))
            .expect("the token");
        let z: u32 = line
            .split(':')
            .nth(1)
            .and_then(|v| v.trim().trim_end_matches(';').parse().ok())
            .expect("a number");
        assert!(z > 10, "above the corner ruler (z-index 10)");
    }

    /// Run JavaScript under node and parse the JSON it prints. Node is required: a
    /// missing node fails the test instead of skipping it.
    fn node_json(script: &str) -> serde_json::Value {
        let out = std::process::Command::new("node")
            .arg("-e")
            .arg(script)
            .output()
            .expect("node is required to run the popover placement tests");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).expect("json")
    }

    /// Run `body` (JavaScript that prints JSON) after the shared placement functions.
    fn run_placement(body: &str) -> serde_json::Value {
        let script = format!(
            "{}\nconst host = freeAreaOf({{ left: 0, top: 0, right: 400, bottom: 300 }}, 24, 24);\n{}",
            include_str!("canvas/popover_place.js"),
            body
        );
        node_json(&script)
    }

    /// The popover goes above when there is room in the free area, flips below when
    /// the ruler band is all that lies above, and is clamped (and falls back to the
    /// below spot) when nothing fits. The rulers' band is never used.
    #[test]
    fn placement_flips_below_near_the_rulers_and_clamps_when_nothing_fits() {
        let result = run_placement(
            "const order = ['above', 'below', 'right', 'left'];
             const pick = (anchor, w, h) => { const spots = spotsAround(anchor, host, w, h, 8, 8, order);
                 return pickSpot(spots, host, w, h, 1); };
             console.log(JSON.stringify({
                 free: [host.left, host.top],
                 above: pick({ left: 100, top: 200, right: 200, bottom: 230 }, 120, 60),
                 near_top: pick({ left: 100, top: 40, right: 200, bottom: 70 }, 120, 60),
                 nothing: pick({ left: 0, top: 24, right: 400, bottom: 300 }, 300, 280),
                 clamped_x: spotsAround({ left: 380, top: 200, right: 400, bottom: 230 }, host, 120, 60, 8, 8, ['below'])[0],
             }));",
        );
        assert_eq!(result["free"], serde_json::json!([24, 24]));
        // Room above: placed above the element.
        assert_eq!(result["above"], serde_json::json!({ "x": 100, "y": 132 }));
        // Above would run into the ruler band: flipped below the element.
        assert_eq!(result["near_top"], serde_json::json!({ "x": 100, "y": 78 }));
        // Nothing fits: the below spot (the area scrolls to it).
        assert_eq!(result["nothing"], serde_json::json!({ "x": 32, "y": 308 }));
        // Along the element the position is clamped inside the free area.
        assert_eq!(
            result["clamped_x"],
            serde_json::json!({ "x": 272, "y": 238 })
        );
    }

    /// The page evaluates each popover script on its own, so the composed script
    /// (shared functions first) must run end to end on stand-in page objects and show
    /// the popover. A missing helper is a ReferenceError and fails here.
    #[test]
    fn the_composed_popover_scripts_run_and_show_the_popover() {
        let harness = r#"
const rect = { left: 0, top: 0, right: 400, bottom: 300, width: 400, height: 300 };
const node = (extra = {}) => Object.assign({
    getBoundingClientRect: () => ({ ...rect }), offsetWidth: 400, offsetHeight: 300,
    clientLeft: 0, clientTop: 0, isConnected: true, dataset: { inverseZoom: '1' }, style: {},
    querySelector: () => null, addEventListener() {}, removeEventListener() {},
    scrollIntoView() {}, focus() {}, setSelectionRange() {}, closest: () => null,
    value: '', selectionStart: 0, selectionEnd: 0, scrollTop: 0, scrollLeft: 0,
}, extra);
const workspace = node();
const canvas = node();
const element = node({ getBoundingClientRect: () => ({ left: 100, top: 60, right: 200, bottom: 90, width: 100, height: 30 }) });
const toolbar = node({ closest: (q) => ({ '.canvas-element': element, '.workspace': workspace, '.canvas': canvas })[q] ?? null });
const box = node({ closest: () => workspace });
const editor = node({ closest: (q) => (q === '.canvas-text-editor' ? box : q === '.workspace' ? workspace : canvas) });
const palette = node({ getBoundingClientRect: () => ({ left: 0, top: 0, right: 120, bottom: 60, width: 120, height: 60 }) });
const ids = { 'canvas-quick-editor': toolbar, 'canvas-text-edit': editor, 'canvas-text-palette': palette };
const document = { getElementById: (id) => ids[id] ?? null, body: node(), activeElement: editor,
    addEventListener() {}, removeEventListener() {} };
class Observer { observe() {} disconnect() {} }
const run = new Function('document', 'dioxus', 'ResizeObserver', 'MutationObserver',
    'requestAnimationFrame', 'cancelAnimationFrame', 'navigator',
    `return (() => { ${SCRIPT} })();`);
run(document, { send() {} }, Observer, Observer, () => 0, () => {}, { platform: 'test' });
console.log(JSON.stringify({ quick: toolbar.style.visibility, palette: palette.style.visibility }));
"#;
        for (script, key) in [
            (PLACE_QUICK_EDITOR, "quick"),
            (PLACE_TEXT_PALETTE, "palette"),
        ] {
            let source = format!(
                "const SCRIPT = {};\n{}",
                serde_json::to_string(script).expect("a string"),
                harness
            );
            let result = node_json(&source);
            assert_eq!(result[key], "visible", "the {key} popover is shown");
        }
    }

    /// The popover scripts use the shared functions and measure the workspace scale
    /// from the whole workspace, not from the free area.
    #[test]
    fn the_popover_scripts_use_the_shared_placement() {
        for script in [
            include_str!("canvas/quick_edit.js"),
            include_str!("canvas/text_palette.js"),
        ] {
            assert!(script.contains("freeAreaOf(") && script.contains("pickSpot("));
            assert!(script.contains("'.canvas-ruler-h'"));
        }
        assert!(
            include_str!("canvas/quick_edit.js")
                .contains("workspace.getBoundingClientRect().width / workspace.offsetWidth")
        );
    }
    use super::*;

    /// MO-5L (L5): the rotation handle sits above the element, and below it when the element is
    /// too near the top for the handle to clear the ruler.
    #[test]
    fn the_rotation_handle_goes_below_an_element_at_the_top() {
        // Room above: 24 px gap, handle centre 24 px above the top edge (zoom 1: top at -32).
        assert_eq!(rotation_handle_top(100.0, 30.0, 400.0, 1.0), -32.0);
        // At the top edge: below the element, centre 24 px under its bottom edge.
        assert_eq!(rotation_handle_top(2.0, 30.0, 400.0, 1.0), 30.0 + 16.0);
        // At the top of a label too short for either side: above, as before.
        assert_eq!(rotation_handle_top(2.0, 30.0, 40.0, 1.0), -32.0);
        // The distances are screen pixels, so they shrink with the zoom.
        assert_eq!(rotation_handle_top(100.0, 30.0, 400.0, 2.0), -16.0);
    }
    use reyin_model::label::Element as LabelElement;
    use reyin_model::units::Um;

    #[test]
    fn zoom_steps_through_the_presets() {
        assert_eq!(
            ZOOM_PRESETS,
            [25, 50, 75, 100, 150, 200, 300, 400, 600, 800]
        );
        assert_eq!(zoom_step(100.0, 1), 150);
        assert_eq!(zoom_step(800.0, 1), 800);
        assert_eq!(zoom_step(540.0, 1), 600);
        assert_eq!(zoom_step(25.0, -1), 25);
        assert_eq!(zoom_step(38.0, 1), 50);
        assert_eq!(zoom_step(120.0, -1), 100);
        assert_eq!(zoom_step(1000.0, -1), 800);
        assert_eq!(zoom_step(25.0, -1), 25);
        assert_eq!(zoom_step(10.0, 1), 25);
    }

    #[test]
    fn handle_styles_keep_the_cursor_and_flip_to_negative_offsets() {
        assert!(handle_style(Handle::Nw, 4.0).contains("cursor:nwse-resize"));
        assert!(handle_style(Handle::E, 4.0).contains("cursor:ew-resize"));
        assert!(handle_style(Handle::Nw, 4.0).contains("left:-4px"));
    }

    fn drag_state(origin: Rect, live: Rect) -> DragState {
        DragState {
            mode: DragMode::Move,
            start_page: (0.0, 0.0),
            start_client: (0.0, 0.0),
            start_local: (0.0, 0.0),
            origin_frames: vec![(0, origin, FramePx::from_rect(origin))],
            live_frames: vec![(0, live)],
            rotation: Rotation::R0,
            guide_px: 0.0,
            moved: true,
        }
    }

    #[test]
    fn a_click_without_movement_commits_nothing() {
        let origin = Rect {
            x: Um(1_000),
            y: Um(2_000),
            w: Um(10_000),
            h: Um(5_000),
        };
        let mut live_moved = origin;
        live_moved.x = Um(3_000);
        assert_eq!(drag_state(origin, origin).changed_frames().count(), 0);
        let changed: Vec<_> = drag_state(origin, live_moved).changed_frames().collect();
        assert_eq!(changed, vec![(0, live_moved)]);
    }

    /// A mount harness that can turn the rulers off and force a failed preview,
    /// so the two regression cases (rulers toggle and preview error) are real
    /// component mounts, not just flag assertions.
    #[component]
    fn TestCanvas(rulers: bool, failed: bool) -> Element {
        use_context_provider(|| crate::PrinterDpi(use_signal(|| None::<u16>)));
        // Every view option is set here, so the mount does not depend on what
        // another test left in the stored view.
        use_hook(move || {
            *snap::SNAP.write() = snap::SnapSettings {
                rulers,
                ..snap::SnapSettings::default()
            };
        });
        let editor = use_signal(|| Editor::new(crate::test_label_document(50_000, 30_000)));
        let selected = use_signal(|| None::<usize>);
        let valid = use_preview(editor);
        let failed_view = use_memo(move || PreviewView::failed("test preview failure".into()));
        let view = if failed { failed_view } else { valid };
        rsx! { Canvas { editor, selected, zoom: 1.0, view } }
    }

    fn mount_canvas(rulers: bool, failed: bool) {
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut dom = VirtualDom::new_with_props(TestCanvas, TestCanvasProps { rulers, failed });
        let edits = dom.rebuild_to_vec();
        assert!(!edits.edits.is_empty(), "the canvas draws something");
    }

    #[test]
    fn a_magnified_preview_is_drawn_crisp_and_a_reduced_one_smooth() {
        // 203 dpi picture of 400 dots shown at 400 canvas px: zoom decides.
        assert!(image_is_magnified(400.0, 400.0, 2.0));
        assert!(image_is_magnified(400.0, 400.0, 1.5));
        // One CSS pixel per dot: identical on 1x screens, crisp on 2x screens.
        assert!(image_is_magnified(400.0, 400.0, 1.0));
        assert!(!image_is_magnified(400.0, 400.0, 0.99));
        assert!(!image_is_magnified(400.0, 400.0, 0.5));
        // A 300 dpi picture (600 dots) drawn into 400 canvas px is already reduced.
        assert!(!image_is_magnified(400.0, 600.0, 1.0));
        assert!(image_is_magnified(400.0, 600.0, 2.0));
        assert!(!image_is_magnified(0.0, 0.0, 4.0));
    }

    #[test]
    fn the_display_picture_gets_more_resolution_as_the_canvas_magnifies() {
        // A 40 x 30 mm label at 203 dpi is 320 x 240 dots, shown 320 canvas px wide.
        assert_eq!(hires_factor(320.0, 320.0, 240.0, 0.25), 1);
        assert_eq!(hires_factor(320.0, 320.0, 240.0, 0.5), 1);
        assert_eq!(hires_factor(320.0, 320.0, 240.0, 1.0), 2);
        assert_eq!(hires_factor(320.0, 320.0, 240.0, 2.0), 4);
        assert_eq!(hires_factor(320.0, 320.0, 240.0, 8.0), 8);
        // A big label stays inside the pixel budget (100 x 150 mm at 203 dpi).
        let k = hires_factor(813.0, 813.0, 1220.0, 8.0);
        assert!(
            k >= 2 && 813.0 * 1220.0 * f64::from(k * k) <= HIRES_MAX_PIXELS,
            "{k}"
        );
        // Nothing to draw, nothing to scale.
        assert_eq!(hires_factor(0.0, 0.0, 0.0, 4.0), 1);
        assert_eq!(hires_factor(320.0, 320.0, 240.0, f64::NAN), 1);
    }

    /// A document with one element of each content kind a double-click reaches.
    fn double_click_document() -> reyin_model::label::LabelDocument {
        let mut doc = crate::test_label_document(50_000, 30_000);
        let mut add = |json: serde_json::Value| {
            doc.elements
                .push(serde_json::from_value(json).expect("test element parses"));
        };
        add(
            serde_json::json!({"type": "rect", "id": "rect", "frame": {"x": 1000, "y": 1000, "w": 5000, "h": 5000}, "strokeUm": 300}),
        );
        add(
            serde_json::json!({"type": "line", "id": "line", "frame": {"x": 1000, "y": 7000, "w": 5000, "h": 1000}, "x2": 5000, "y2": 0, "thicknessUm": 300}),
        );
        add(
            serde_json::json!({"type": "barcode", "id": "barcode", "frame": {"x": 1000, "y": 9000, "w": 30000, "h": 10000}, "symbology": "code128", "data": "12345678", "moduleUm": 200, "heightUm": 8000}),
        );
        add(
            serde_json::json!({"type": "qr", "id": "qr", "frame": {"x": 33000, "y": 1000, "w": 10000, "h": 10000}, "payload": {"format": "url", "url": "https://reyin.example.com"}, "ecc": "M", "minModuleUm": 400}),
        );
        add(
            serde_json::json!({"type": "date", "id": "date", "frame": {"x": 1000, "y": 20000, "w": 20000, "h": 5000}, "format": "dd/MM/yyyy"}),
        );
        add(
            serde_json::json!({"type": "counter", "id": "counter", "frame": {"x": 1000, "y": 26000, "w": 20000, "h": 5000}, "name": "serial", "start": 1, "step": 1, "pad": 4}),
        );
        add(
            serde_json::json!({"type": "group", "id": "group", "frame": {"x": 22000, "y": 12000, "w": 5000, "h": 5000}, "children": []}),
        );
        add(
            serde_json::json!({"type": "image", "id": "image", "frame": {"x": 39000, "y": 12000, "w": 5000, "h": 5000}, "source": "sha256:0000000000000000000000000000000000000000000000000000000000000000"}),
        );
        add(
            serde_json::json!({"type": "matrix2d", "id": "matrix2d", "frame": {"x": 39000, "y": 20000, "w": 5000, "h": 5000}, "symbology": "datamatrix", "data": "x", "moduleUm": 400}),
        );
        add(
            serde_json::json!({"type": "raw-passthrough", "id": "raw", "frame": {"x": 39000, "y": 27000, "w": 5000, "h": 2000}, "language": "zpl", "data": "^XA^XZ"}),
        );
        add(
            serde_json::json!({"type": "text", "id": "locked-text", "text": "locked", "locked": true, "frame": {"x": 30000, "y": 26000, "w": 8000, "h": 3000}}),
        );
        doc
    }

    #[test]
    fn a_double_click_edits_text_and_opens_the_content_of_every_other_kind() {
        let doc = double_click_document();
        let find = |id: &str| {
            let index = doc
                .elements
                .iter()
                .position(|e| e.common().id == id)
                .expect(id);
            (index, &doc.elements[index])
        };
        let (index, text) = find("t1");
        assert_eq!(
            double_click_action(index, text, &[]),
            Some(DoubleClick::EditText(index)),
            "text enters in-place typing"
        );
        for (id, fold) in [
            ("rect", Some("insp-shape")),
            ("line", Some("insp-line")),
            ("barcode", Some("insp-barcode")),
            ("qr", Some("insp-qr")),
            ("date", Some("insp-date")),
            ("counter", Some("insp-counter")),
            // Kinds with no editable content still open the Inspector, at its
            // top, so a double-click is never a no-op.
            ("group", None),
            ("image", None),
            ("matrix2d", None),
            ("raw", None),
        ] {
            let (index, element) = find(id);
            assert_eq!(
                double_click_action(index, element, &[]),
                Some(DoubleClick::ShowContent { index, fold }),
                "{id}"
            );
        }
        // Locked means read-only: the text does not type in place, it opens the
        // Inspector's (disabled) Content section instead.
        let (index, locked) = find("locked-text");
        assert_eq!(
            double_click_action(index, locked, &[]),
            Some(DoubleClick::ShowContent {
                index,
                fold: Some("insp-text")
            })
        );
    }

    /// The editor the double-click wiring reads: real declarations, real texts.
    pub(super) fn variable_texts_editor() -> Editor {
        use reyin_model::label::{VariableDecl, VariableKind};
        let mut doc = crate::test_label_document(50_000, 30_000);
        for (id, text) in [
            ("lone", "{{number price \"#,##0.00\"}}"),
            ("words", "Total {{price}}"),
            ("pair", "{{concat first price}}"),
            ("secret", "{{pin}}"),
            ("undeclared", "{{today}}"),
            ("plain", "Hello"),
        ] {
            doc.elements.push(
                serde_json::from_value(serde_json::json!({
                    "type": "text", "id": id, "text": text,
                    "frame": {"x": 1000, "y": 1000, "w": 30000, "h": 5000}
                }))
                .expect("text parses"),
            );
        }
        let decl = |key: &str, kind| VariableDecl {
            key: key.into(),
            kind,
            label: key.into(),
            required: false,
            default: None,
        };
        let mut editor = Editor::new(doc);
        let kinds = [
            decl("price", VariableKind::Number { pattern: None }),
            decl("first", VariableKind::Text { max_len: None }),
            decl("pin", VariableKind::Secret { multiline: false }),
        ];
        for (i, mut v) in kinds.into_iter().enumerate() {
            v.default = match v.key.as_str() {
                "price" => Some(serde_json::json!(8.99)),
                "first" => Some(serde_json::json!("x")),
                _ => None,
            };
            editor.add_variable(v, i).expect("declared");
        }
        editor
    }

    /// The canvas handler's own function, on a real label: only a text that is one
    /// variable tag opens the value, and only when the panel has a box for it.
    #[test]
    fn a_double_click_opens_the_value_of_a_lone_variable_only() {
        let editor = variable_texts_editor();
        let at = |id: &str| {
            let index = editor
                .document()
                .elements
                .iter()
                .position(|e| e.common().id == id)
                .expect(id);
            double_click_for(&editor, index).map(|a| (index, a))
        };
        let value = |id: &str, key: &str| {
            let (index, _) = at(id).expect(id);
            Some((
                index,
                DoubleClick::EditValue {
                    index,
                    key: key.into(),
                },
            ))
        };
        assert_eq!(at("lone"), value("lone", "price"));
        // Two variables: the one that comes first in the text.
        assert_eq!(at("pair"), value("pair", "first"));
        // Words around the tag, a Secret (no value box), a tag naming no
        // variable and plain words all keep typing in place.
        for id in ["words", "secret", "undeclared", "plain"] {
            let (index, action) = at(id).expect(id);
            assert_eq!(action, DoubleClick::EditText(index), "{id}");
        }
    }

    #[test]
    fn the_inline_text_editor_puts_the_text_and_the_caret_in_the_element() {
        #[component]
        fn EditingCanvas() -> Element {
            let dpi = use_signal(|| None::<u16>);
            use_context_provider(move || crate::PrinterDpi(dpi));
            let editor = use_signal(|| Editor::new(double_click_document()));
            let selected = use_signal(|| Some(0usize));
            let view = use_preview(editor);
            use_hook(|| {
                *TEXT_EDIT.write() = Some("t1".to_string());
                *selection::SELECTION.write() = selection::Selection::single(0);
            });
            rsx! { Canvas { editor, selected, zoom: 1.0, view } }
        }
        let mut dom = VirtualDom::new(EditingCanvas);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        for needed in [
            "id=\"canvas-text-edit\"",
            "canvas-text-edit-input",
            "Reyin printer test",
            "autofocus",
            "canvas-element selected",
        ] {
            assert!(html.contains(needed), "missing {needed}: {html}");
        }
        // The typing box is a child of the selected element's overlay, so it sits
        // exactly on the element and moves with it.
        let source = include_str!("canvas.rs");
        let overlay = source
            .find("if text_edit == Some(index) {")
            .expect("the editor is mounted in the overlay");
        let element = source
            .find("class: if is_selected && primary")
            .expect("overlay");
        assert!(
            overlay > element,
            "the editor is rendered inside the overlay"
        );
    }

    #[test]
    fn a_typing_box_follows_the_element_id_across_a_reorder() {
        let doc = double_click_document();
        let mut reversed = doc.clone();
        reversed.elements.reverse();
        let ed = Editor::new(doc.clone());
        let before = text_edit_index(&ed, "t1").expect("t1");
        let reordered = Editor::new(reversed);
        let after = text_edit_index(&reordered, "t1").expect("t1 after reorder");
        assert_ne!(before, after, "the index changed");
        assert_eq!(
            reordered.document().elements[after].common().id,
            "t1",
            "the box still points at the same element"
        );
        assert_eq!(text_edit_index(&reordered, "gone"), None);
    }

    #[test]
    fn text_edit_keys_apply_cancel_and_add_lines() {
        use TextEditKey::*;
        // Plain Enter applies on a computer; on a phone it adds a line (MO-5L).
        let plain_enter = if crate::inspector::fields::ENTER_APPLIES {
            Apply
        } else {
            Newline
        };
        assert_eq!(text_edit_key("Enter", false, false), plain_enter);
        assert_eq!(text_edit_key("Enter", true, false), Newline);
        assert_eq!(text_edit_key("Escape", false, false), Cancel);
        // The input method owns the key while it is composing.
        assert_eq!(text_edit_key("Enter", false, true), Ignore);
        assert_eq!(text_edit_key("Escape", false, true), Ignore);
        assert_eq!(text_edit_key("a", false, false), Ignore);
    }

    #[test]
    fn finishing_an_edit_applies_one_undo_step_or_keeps_the_old_text() {
        fn text_of(ed: &Editor) -> String {
            match &ed.document().elements[0] {
                LabelElement::Text(t) => t.text.clone(),
                _ => panic!("text"),
            }
        }
        fn app() -> Element {
            let mut editor = use_signal(|| Editor::new(double_click_document()));
            use_hook(move || {
                let before = editor.read().document().clone();
                *TEXT_EDIT.write() = Some("t1".to_string());
                finish_text_edit(editor, 0, None, false, "Changed".to_string());
                assert_eq!(text_of(&editor.read()), "Changed");
                assert_eq!(editor.read().document().schema_version, 3);
                assert!(matches!(editor.read().document().elements[0],
                    LabelElement::Text(ref text) if text.underline));
                assert!(TEXT_EDIT().is_none(), "the typing box is closed");
                // Exactly one undo step brings the old text back.
                editor.write().undo();
                assert_eq!(&before, editor.read().document());
                assert_eq!(text_of(&editor.read()), "Reyin printer test");
                assert!(matches!(editor.read().document().elements[0],
                    LabelElement::Text(ref text) if !text.underline));
                // Escape/cancel keeps the old text and starts no undo step.
                finish_text_edit(editor, 0, None, true, "Nope".to_string());
                assert_eq!(text_of(&editor.read()), "Reyin printer test");
                assert!(editor.write().undo().is_none(), "nothing to undo");
            });
            rsx! { span { "ok" } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }

    thread_local! {
        /// What the unmounted typing box left in the document.
        static UNMOUNTED_TEXT: std::cell::RefCell<Option<String>> =
            const { std::cell::RefCell::new(None) };
    }

    /// The typing box as HTML for one text element (given as JSON).
    fn typing_box_html(text: serde_json::Value) -> String {
        #[component]
        fn Host(text: serde_json::Value) -> Element {
            let editor = use_signal(|| {
                let mut doc = crate::test_label_document(50_000, 30_000);
                doc.elements.clear();
                doc.elements
                    .push(serde_json::from_value(text.clone()).expect("a text element"));
                doc.schema_version = reyin_model::label::TEXT_RUNS_SCHEMA_VERSION;
                Editor::new(doc)
            });
            rsx! { CanvasTextEditor { editor, index: 0, printer_dpi: None, zoom: 1.0 } }
        }
        let mut dom = VirtualDom::new_with_props(Host, HostProps { text });
        dom.rebuild_in_place();
        dioxus_ssr::render(&dom)
    }

    #[test]
    fn the_typing_box_draws_styled_parts_behind_a_plain_box() {
        // A bold italic text with Windows line ends whose word "big" is regular.
        let html = typing_box_html(serde_json::json!({
            "type": "text", "id": "t1", "frame": {"x": 1000, "y": 1000, "w": 30000, "h": 9000},
            "text": "Hello\r\nbig world", "weight": 700, "italic": true, "underline": true,
            "runs": [{"start": 7, "len": 3, "weight": 400}]
        }));
        assert!(
            html.contains("class=\"canvas-text-editor styled\""),
            "{html}"
        );
        // The box is set plain: one weight, upright, no lines. The layer draws them.
        assert!(html.contains("data-font-weight=\"400\""), "{html}");
        assert!(html.contains("data-italic=\"false\""), "{html}");
        assert!(html.contains("data-underline=\"false\""), "{html}");
        assert!(
            html.contains("<span class=\"run-b run-i run-u\">Hello</span>"),
            "{html}"
        );
        // The run followed its word when the line end became the box's own.
        assert!(
            html.contains("<span class=\"run-i run-u\">big</span>"),
            "{html}"
        );
        assert!(
            html.contains("<span class=\"run-b run-i run-u\">world</span>"),
            "{html}"
        );
        assert!(
            !html.contains('\r'),
            "the draft has the box's line ends: {html}"
        );
        // The layer comes before the box, so the box is on top of it.
        let layer = html.find("id=\"canvas-text-mirror\"").expect("the layer");
        let field = html.find("id=\"canvas-text-edit\"").expect("the box");
        assert!(layer < field);

        // Without styled parts the box shows its own text in its own style.
        let html = typing_box_html(serde_json::json!({
            "type": "text", "id": "t1", "frame": {"x": 1000, "y": 1000, "w": 30000, "h": 9000},
            "text": "Hello", "weight": 700, "italic": true
        }));
        assert!(html.contains("class=\"canvas-text-editor\""), "{html}");
        assert!(html.contains("data-font-weight=\"700\""), "{html}");
        assert!(html.contains("data-italic=\"true\""), "{html}");
        assert!(!html.contains("run-"), "{html}");
    }

    #[test]
    fn unmounting_the_typing_box_applies_the_draft() {
        #[component]
        fn DropProbe() -> Element {
            let editor = use_signal(|| Editor::new(double_click_document()));
            let draft = use_signal(|| "Changed on the way out".to_string());
            use_drop(move || {
                finish_text_edit(editor, 0, None, false, draft());
                let text = match &editor.read().document().elements[0] {
                    LabelElement::Text(t) => t.text.clone(),
                    _ => String::new(),
                };
                UNMOUNTED_TEXT.with(|cell| *cell.borrow_mut() = Some(text));
            });
            rsx! { span { "typing" } }
        }
        UNMOUNTED_TEXT.with(|cell| *cell.borrow_mut() = None);
        let mut dom = VirtualDom::new(DropProbe);
        dom.rebuild_in_place();
        drop(dom);
        UNMOUNTED_TEXT.with(|cell| {
            assert_eq!(
                cell.borrow().as_deref(),
                Some("Changed on the way out"),
                "an unmount applies the draft instead of dropping it"
            );
        });
        // A cancelled edit is the exception: it keeps the old text.
        #[component]
        fn CancelProbe() -> Element {
            let editor = use_signal(|| Editor::new(double_click_document()));
            let draft = use_signal(|| "Must not apply".to_string());
            use_drop(move || {
                finish_text_edit(editor, 0, None, true, draft());
                let text = match &editor.read().document().elements[0] {
                    LabelElement::Text(t) => t.text.clone(),
                    _ => String::new(),
                };
                UNMOUNTED_TEXT.with(|cell| *cell.borrow_mut() = Some(text));
            });
            rsx! { span { "typing" } }
        }
        UNMOUNTED_TEXT.with(|cell| *cell.borrow_mut() = None);
        let mut dom = VirtualDom::new(CancelProbe);
        dom.rebuild_in_place();
        drop(dom);
        UNMOUNTED_TEXT.with(|cell| {
            assert_eq!(
                cell.borrow().as_deref(),
                Some("Reyin printer test"),
                "Escape/cancel keeps the old text"
            );
        });
    }

    #[test]
    fn the_canvas_mounts_with_and_without_rulers_and_with_a_failed_preview() {
        mount_canvas(true, false);
        mount_canvas(false, false);
        mount_canvas(true, true);
        mount_canvas(false, true);
    }

    #[test]
    fn chrome_keeps_the_canvas_body_independent_of_the_rulers_toggle() {
        let rulers_off = canvas_chrome(true, false);
        assert!(!rulers_off.show_rulers);
        assert!(
            rulers_off.show_canvas,
            "the label must stay when rulers are off"
        );
        assert!(!rulers_off.show_preview_error);
        let failed = canvas_chrome(false, false);
        assert!(!failed.show_rulers);
        assert!(failed.show_canvas);
        assert!(
            failed.show_preview_error,
            "a failed preview must still show its message"
        );
        let both = canvas_chrome(true, true);
        assert!(both.show_rulers && both.show_canvas && !both.show_preview_error);
    }

    #[test]
    fn an_element_is_named_by_kind_id_text_and_place() {
        let doc = double_click_document();
        let ed = Editor::new(doc.clone());
        let total = doc.elements.len();
        let text_index = doc
            .elements
            .iter()
            .position(|e| e.common().id == "t1")
            .expect("text element");
        let name = element_accessible_name(&ed, &doc.elements[text_index], text_index, total, None);
        assert!(name.starts_with("Text t1: Reyin printer test"), "{name}");
        assert!(
            name.contains(&format!("layer {} of {total}", text_index + 1)),
            "{name}"
        );
        let rect = doc
            .elements
            .iter()
            .position(|e| e.common().id == "rect")
            .expect("rect element");
        let name = element_accessible_name(&ed, &doc.elements[rect], rect, total, Some("too big"));
        assert!(name.starts_with("Rectangle rect, layer"), "{name}");
        assert!(name.ends_with("cannot be drawn"), "{name}");
        let locked = doc
            .elements
            .iter()
            .position(|e| e.common().id == "locked-text")
            .expect("locked element");
        assert!(
            element_accessible_name(&ed, &doc.elements[locked], locked, total, None)
                .contains(", locked")
        );
    }

    #[test]
    fn a_text_with_variables_is_named_by_words_never_by_its_template_or_values() {
        let ed = variable_texts_editor();
        let name_of = |id: &str| {
            let i = ed
                .document()
                .elements
                .iter()
                .position(|e| e.common().id == id)
                .expect("element");
            element_accessible_name(&ed, &ed.document().elements[i], i, 9, None)
        };
        let place = |id: &str| {
            let i = ed
                .document()
                .elements
                .iter()
                .position(|e| e.common().id == id)
                .expect("element");
            format!(", layer {} of 9", i + 1)
        };
        let exact = |id: &str, words: &str| {
            let suffix = if words.is_empty() {
                String::new()
            } else {
                format!(": {words}")
            };
            format!("Text {id}{suffix}{}", place(id))
        };
        assert_eq!(name_of("lone"), exact("lone", "Price"));
        assert_eq!(name_of("words"), exact("words", "Total Price"));
        assert_eq!(name_of("pair"), exact("pair", "First Price"));
        assert_eq!(name_of("secret"), exact("secret", "Pin"));
        assert_eq!(name_of("undeclared"), exact("undeclared", ""));
        assert_eq!(name_of("plain"), exact("plain", "Hello"));
    }

    #[test]
    fn a_long_text_is_cut_in_its_name() {
        let element: LabelElement = serde_json::from_value(serde_json::json!({
            "type": "text", "id": "long", "frame": {"x": 0, "y": 0, "w": 1000, "h": 1000},
            "text": "a  very\nlong text that goes on and on and on past forty characters"
        }))
        .expect("text element");
        let name = element_accessible_name(
            &Editor::new(crate::test_label_document(10_000, 10_000)),
            &element,
            0,
            1,
            None,
        );
        assert!(
            name.contains("a very long text that goes on and on and..."),
            "{name}"
        );
        assert!(name.contains("..."), "{name}");
    }

    #[test]
    fn the_selection_is_announced_in_words() {
        assert_eq!(selection_announcement(0, None), "No elements selected");
        assert_eq!(
            selection_announcement(1, Some("Text t1")),
            "1 element selected: Text t1"
        );
        assert_eq!(
            selection_announcement(4, Some("Text t1")),
            "4 elements selected"
        );
    }

    /// The canvas as HTML with the given selection published first.
    fn canvas_html_with(select: &'static [usize]) -> String {
        #[component]
        fn Host(select: &'static [usize]) -> Element {
            let dpi = use_signal(|| None::<u16>);
            use_context_provider(move || crate::PrinterDpi(dpi));
            let editor = use_signal(|| Editor::new(double_click_document()));
            let selected = use_signal(|| select.first().copied());
            let view = use_preview(editor);
            use_hook(|| {
                let mut next = selection::Selection::default();
                for index in select {
                    next.add(*index);
                }
                *selection::SELECTION.write() = next;
            });
            rsx! { Canvas { editor, selected, zoom: 1.0, view } }
        }
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut dom = VirtualDom::new_with_props(Host, HostProps { select });
        dom.rebuild_in_place();
        dioxus_ssr::render(&dom)
    }

    #[test]
    fn the_tab_stop_is_the_last_focused_entry_else_the_primary_else_the_first() {
        let items = [2, 4, 7];
        assert_eq!(list_tab_stop(&items, Some(4), Some(7)), Some(4));
        assert_eq!(list_tab_stop(&items, None, Some(7)), Some(7));
        assert_eq!(list_tab_stop(&items, None, None), Some(2));
        // An entry that is gone (deleted, hidden) is not a stop.
        assert_eq!(list_tab_stop(&items, Some(9), Some(4)), Some(4));
        assert_eq!(list_tab_stop(&items, Some(9), Some(8)), Some(2));
        assert_eq!(list_tab_stop(&[], Some(1), Some(1)), None);
    }

    #[test]
    fn the_list_keys_move_select_toggle_and_extend() {
        let items = [2, 4, 7];
        let key = |k: &str, command: bool, shift: bool| list_key(&items, 4, k, command, shift);
        assert_eq!(
            key("ArrowDown", false, false),
            Some(ListKey::Move {
                to: 7,
                extend: false
            })
        );
        assert_eq!(
            key("ArrowUp", false, false),
            Some(ListKey::Move {
                to: 2,
                extend: false
            })
        );
        assert_eq!(
            key("Home", false, false),
            Some(ListKey::Move {
                to: 2,
                extend: false
            })
        );
        assert_eq!(
            key("End", false, false),
            Some(ListKey::Move {
                to: 7,
                extend: false
            })
        );
        assert_eq!(
            key("ArrowDown", false, true),
            Some(ListKey::Move {
                to: 7,
                extend: true
            })
        );
        assert_eq!(key(" ", false, false), Some(ListKey::Select));
        assert_eq!(key("Enter", false, false), Some(ListKey::Select));
        assert_eq!(key(" ", true, false), Some(ListKey::Toggle));
        // The ends stop; they do not wrap.
        assert_eq!(
            list_key(&items, 7, "ArrowDown", false, false),
            Some(ListKey::Move {
                to: 7,
                extend: false
            })
        );
        // Tab and the canvas shortcuts are not the list's.
        assert_eq!(key("Tab", false, false), None);
        assert_eq!(key("Delete", false, false), None);
        assert_eq!(key("ArrowLeft", false, false), None);
        // An entry that is not in the list has no keys.
        assert_eq!(list_key(&items, 5, "ArrowDown", false, false), None);
    }

    #[test]
    fn moving_focus_never_changes_the_selection() {
        let mut selection = Selection::default();
        for i in [0, 1, 2] {
            selection.add(i);
        }
        let moved = selection_after(
            &selection,
            1,
            ListKey::Move {
                to: 2,
                extend: false,
            },
        );
        assert_eq!(moved, selection, "plain focus moves leave the set alone");
        // Space or Enter replaces it; Ctrl/Cmd+Space toggles; Shift+arrow extends.
        let chosen = selection_after(&selection, 1, ListKey::Select);
        assert_eq!(chosen.indices(), vec![1]);
        let toggled = selection_after(&selection, 1, ListKey::Toggle);
        assert_eq!(toggled.indices(), vec![0, 2]);
        let extended = selection_after(
            &Selection::single(0),
            0,
            ListKey::Move {
                to: 3,
                extend: true,
            },
        );
        assert_eq!(extended.indices(), vec![0, 3]);
    }

    #[test]
    fn the_list_mirrors_the_canvas_selection_without_moving_the_tab_stop() {
        let html = canvas_html_with(&[0, 1, 2]);
        assert_eq!(html.matches("aria-selected=\"true\"").count(), 3, "{html}");
        // Selecting three does not turn three entries into Tab stops.
        assert_eq!(
            html.matches("role=\"option\" tabindex=\"0\"").count(),
            1,
            "{html}"
        );
    }

    #[test]
    fn every_drawn_element_is_a_named_tab_stop_inside_the_canvas() {
        let html = canvas_html_with(&[]);
        let canvas_at = html.find("id=\"reyin-canvas\"").expect("canvas root");
        let list_at = html.find("role=\"listbox\"").expect("accessible list");
        assert!(list_at > canvas_at, "the list is inside the canvas: {html}");
        let doc = double_click_document();
        let drawn = doc.elements.iter().filter(|e| !e.common().hidden).count();
        assert_eq!(html.matches("role=\"option\"").count(), drawn, "{html}");
        // Exactly one option is a Tab stop; the rest are reached by the arrow keys.
        assert_eq!(
            html.matches("role=\"option\" tabindex=\"0\"").count(),
            1,
            "{html}"
        );
        assert_eq!(
            html.matches("role=\"option\" tabindex=\"-1\"").count(),
            drawn - 1,
            "{html}"
        );
        assert!(html.contains("aria-multiselectable=\"true\""), "{html}");
        for needed in [
            "Text t1: Reyin printer test",
            "Rectangle rect",
            "aria-label=\"Label elements\"",
        ] {
            assert!(html.contains(needed), "missing {needed}: {html}");
        }
        assert!(
            html.contains("role=\"status\""),
            "live region exists: {html}"
        );
        assert!(html.contains("No elements selected"), "{html}");
    }

    #[test]
    fn the_selection_is_spoken_and_named_on_the_canvas() {
        let html = canvas_html_with(&[0, 1, 2]);
        assert!(html.contains("3 elements selected"), "{html}");
        assert!(
            html.contains(", 3 selected,"),
            "the canvas name counts them: {html}"
        );
        assert_eq!(html.matches("aria-selected=\"true\"").count(), 3, "{html}");
        let one = canvas_html_with(&[1]);
        assert!(one.contains("1 element selected: "), "{one}");
        assert_eq!(one.matches("aria-selected=\"true\"").count(), 1, "{one}");
    }

    #[test]
    fn the_properties_panel_says_it_edits_one_of_several_selected_elements() {
        #[component]
        fn Host() -> Element {
            let dpi = use_signal(|| None::<u16>);
            use_context_provider(move || crate::PrinterDpi(dpi));
            let editor = use_signal(|| Editor::new(double_click_document()));
            let selected = use_signal(|| Some(1usize));
            let view = use_preview(editor);
            use_hook(|| {
                let mut next = selection::Selection::default();
                for index in [0, 1, 2] {
                    next.add(index);
                }
                *selection::SELECTION.write() = next;
            });
            rsx! { crate::inspector::PropertiesPane { editor, selected, view } }
        }
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut dom = VirtualDom::new(Host);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(
            html.contains("Editing 1 of 3 selected elements"),
            "the panel says it edits one of several: {html}"
        );
        // Only the primary element's fields are shown, not the other two.
        let ids: Vec<String> = double_click_document()
            .elements
            .iter()
            .take(3)
            .map(|e| e.common().id.clone())
            .collect();
        let header_at = html.find("selected-name").expect("the element header");
        let header = &html[header_at
            ..html[header_at..]
                .find("</p>")
                .map_or(html.len(), |n| header_at + n)];
        assert!(header.contains(&ids[1]), "{header}");
        assert!(
            !header.contains(&ids[0]) && !header.contains(&ids[2]),
            "{header}"
        );
        assert!(!html.contains("3 elements</span>"), "{html}");
        // Other selected elements never become edit targets.
        assert_eq!(
            crate::inspector::selection::published_or_single(Some(1), &[]),
            vec![1],
            "the panel edits the primary only"
        );
    }

    #[test]
    fn the_canvas_accessibility_contract_is_the_documented_one() {
        assert_eq!(CANVAS_TABINDEX, "0", "the canvas is a Tab stop");
        assert_eq!(CANVAS_ROLE, "application");
        assert_eq!(CANVAS_ROLEDESCRIPTION, "label canvas");
        // The browser walkthrough checks these attributes on the rendered DOM
        // (tabindex, role, aria-roledescription) rather than the source text.
    }

    #[test]
    fn keyboard_intents_cover_the_canvas_bindings() {
        use CanvasKey::*;
        // Selection: Alt+Space toggles; Cmd+Space and Ctrl+Space stay with the OS/IME.
        assert_eq!(
            canvas_key_intent(" ", false, true, false, false),
            Some(ToggleMember)
        );
        assert_eq!(canvas_key_intent(" ", true, false, false, false), None);
        assert_eq!(
            canvas_key_intent(" ", false, false, false, false),
            Some(SpaceDown)
        );
        assert_eq!(
            canvas_key_intent("Spacebar", false, true, false, false),
            Some(ToggleMember)
        );
        // Bracket cycling reports direction; cycle_primary is tested separately.
        assert_eq!(
            canvas_key_intent("[", false, false, false, false),
            Some(CyclePrimary(-1))
        );
        assert_eq!(
            canvas_key_intent("]", false, false, false, false),
            Some(CyclePrimary(1))
        );
        // Clipboard/delete/select all on the focused canvas.
        assert_eq!(
            canvas_key_intent("a", true, false, false, false),
            Some(SelectAll)
        );
        assert_eq!(
            canvas_key_intent("c", true, false, false, false),
            Some(Copy)
        );
        assert_eq!(canvas_key_intent("x", true, false, false, false), Some(Cut));
        assert_eq!(
            canvas_key_intent("v", true, false, false, false),
            Some(Paste)
        );
        assert_eq!(
            canvas_key_intent("Delete", false, false, false, false),
            Some(Delete)
        );
        // Space+arrow pans; plain arrows nudge (Shift 5 mm).
        assert_eq!(
            canvas_key_intent("ArrowRight", false, false, false, true),
            Some(Pan(40, 0))
        );
        assert_eq!(
            canvas_key_intent("ArrowRight", false, false, false, false),
            Some(Nudge(crate::actions::NUDGE_SMALL_UM, 0))
        );
        assert_eq!(
            canvas_key_intent("ArrowDown", false, false, true, false),
            Some(Nudge(0, crate::actions::NUDGE_BIG_UM))
        );
        // Zoom keys when the canvas has focus.
        assert_eq!(
            canvas_key_intent("0", false, false, false, false),
            Some(ZoomFit)
        );
        assert_eq!(
            canvas_key_intent("+", false, false, false, false),
            Some(ZoomIn)
        );
        assert_eq!(
            canvas_key_intent("-", false, false, false, false),
            Some(ZoomOut)
        );
        assert_eq!(
            canvas_key_intent("Escape", false, false, false, false),
            Some(Escape)
        );
        assert_eq!(canvas_key_intent("c", false, false, false, false), None);
    }

    #[test]
    fn a_150mm_preview_renders_under_the_budget() {
        // Performance budget: the first preview for a 150 x 150 mm label
        // at 203 dpi must render in under 500 ms on the reference Mac.
        let ed = Editor::new(crate::test_label_document(150_000, 150_000));
        let resolved = ed
            .resolve(&reyin_editor_core::DataRecord::new())
            .expect("resolves");
        let start = std::time::Instant::now();
        let png = crate::preview_png(&resolved).expect("preview");
        let elapsed = start.elapsed();
        eprintln!(
            "150 mm preview: {} ms ({} bytes)",
            elapsed.as_millis(),
            png.len()
        );
        assert!(!png.is_empty());
        assert!(elapsed.as_millis() < 500, "preview took {elapsed:?}");
    }

    #[test]
    fn a_drag_commit_is_under_the_budget() {
        // The live overlay moves locally; only mouse-up writes frame commands.
        let mut ed = Editor::new(crate::test_label_document(150_000, 150_000));
        for index in 0..3 {
            let element: LabelElement = serde_json::from_value(serde_json::json!({
                "type": "rect", "id": format!("r{index}"),
                "frame": {"x": 1000, "y": 1000, "w": 10000, "h": 5000}, "strokeUm": 300
            }))
            .expect("rect");
            ed.apply(reyin_editor_core::Command::AddElement { element, index })
                .expect("add");
        }
        let start = std::time::Instant::now();
        for index in 0..3 {
            let mut frame = ed.document().elements[index].common().frame;
            frame.x = Um(frame.x.0 + 500);
            ed.set_frame(index, frame).expect("commit");
        }
        let elapsed = start.elapsed();
        eprintln!("drag commit (3 elements): {} ms", elapsed.as_millis());
        assert!(elapsed.as_millis() < 100, "drag commit took {elapsed:?}");
    }
}

#[cfg(test)]
mod typing_size_tests {
    /// The canvas is drawn at PREVIEW_DPI whatever the label's resolution, so the typing
    /// box must not scale with the label's dpi.
    #[test]
    fn the_typing_box_scale_follows_the_canvas_not_the_label_resolution() {
        let scale = super::typing_px_per_pt();
        assert!((scale - f64::from(super::PREVIEW_DPI) / 72.0).abs() < 1e-9);
        assert!(
            (scale * 10.0 - 28.19).abs() < 0.1,
            "10 pt is about 28 canvas pixels"
        );
    }
}
