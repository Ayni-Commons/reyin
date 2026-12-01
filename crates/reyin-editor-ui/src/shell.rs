//! The approved shell frame (S-00 Presets and S-01B Design workspace): the
//! global 72 px rail with its pinned flyout stack, the uncapped Canvas, and the
//! dockable Element Properties and Layers cards. The side panels start
//! collapsed unless the Settings choice or a startup pin opens them. The shell
//! owns only the frame and the mount points; the Inspector, library and print-flow modules replace the
//! panel bodies.

use crate::actions;
use crate::canvas::PreviewView;
use crate::panel_dock::{self, Location, Panel};
use crate::ui::card::{Card, PanelSide};
use crate::ui::icons::{ChevronLeft, ChevronRight, Close, Folder, Hash, Home};
use crate::{ElementInspector, VariableTable};
use dioxus::prelude::*;
use reyin_editor_core::Editor;

/// Flyouts in rail order. The startup preference only contains explicitly pinned panels.
const FLYOUTS: [(&str, &str); 4] = [
    ("shapes", "Shapes"),
    ("icons", "Icon Library"),
    ("templates", "Templates"),
    ("variables", "Variables"),
];
const PINS_SETTING: &str = "design-pinned-flyouts";

pub(crate) static RAIL_OPEN: GlobalSignal<bool> = Signal::global(|| !load_pins().is_empty());
pub(crate) static RAIL_PINS: GlobalSignal<Vec<&'static str>> = Signal::global(load_pins);
static OPEN_FLYOUTS: GlobalSignal<Vec<&'static str>> = Signal::global(load_pins);
pub(crate) static LAYERS_OPEN: GlobalSignal<bool> = Signal::global(|| {
    crate::panels_default_from_storage() || panel_pinned_in_storage("layers-card")
});
pub(crate) static OVERLAY_PANEL: GlobalSignal<Option<&'static str>> = Signal::global(|| None);

fn load_pins() -> Vec<&'static str> {
    let stored = crate::storage::read_setting(PINS_SETTING).unwrap_or_default();
    FLYOUTS
        .iter()
        .map(|(id, _)| *id)
        .filter(|id| stored.split(',').any(|saved| saved == *id))
        .collect()
}

fn toggle_rail_pin(id: &'static str) {
    let mut pins = RAIL_PINS.peek().clone();
    if pins.contains(&id) {
        pins.retain(|pin| *pin != id);
    } else {
        pins.push(id);
    }
    crate::storage::write_setting(PINS_SETTING, &pins.join(","));
    *RAIL_PINS.write() = pins;
}

fn show_flyout(id: &'static str) {
    if !OPEN_FLYOUTS.peek().contains(&id) {
        OPEN_FLYOUTS.write().push(id);
    }
    set_rail_open(true);
}

fn toggle_flyout(id: &'static str) {
    if RAIL_OPEN() && OPEN_FLYOUTS.peek().contains(&id) {
        OPEN_FLYOUTS.write().retain(|open| *open != id);
    } else {
        show_flyout(id);
    }
}

pub(crate) fn show_variables() {
    show_flyout("variables");
    if crate::layout::current().rail_docked() {
        close_overlay();
    } else {
        open_overlay("rail");
    }
}

fn set_rail_open(open: bool) {
    *RAIL_OPEN.write() = open;
}

pub(crate) fn reset_rail() {
    crate::storage::write_setting(PINS_SETTING, "");
    *RAIL_PINS.write() = Vec::new();
    *OPEN_FLYOUTS.write() = Vec::new();
    set_rail_open(false);
    for panel in Panel::ALL {
        crate::storage::write_setting(panel.id(), "0");
    }
    *PANEL_PINS.write() = [false; 2];
    *ELEMENT_OPEN.write() = false;
    panel_dock::reset();
    crate::rail_layout::reset();
    crate::toolbar_layout::reset();
}

pub(crate) fn panel_pinned_in_storage(id: &str) -> bool {
    match crate::storage::read_setting(id).as_deref() {
        Some(value) => value == "1",
        // The former Inspector pin carries over to Element Properties until the
        // person saves a choice for it.
        None => {
            id == "element-properties"
                && crate::storage::read_setting("inspector").as_deref() == Some("1")
        }
    }
}

static PANEL_PINS: GlobalSignal<[bool; 2]> =
    Signal::global(|| Panel::ALL.map(|panel| panel_pinned_in_storage(panel.id())));

pub(crate) static ELEMENT_OPEN: GlobalSignal<bool> = Signal::global(|| {
    crate::panels_default_from_storage() || panel_pinned_in_storage("element-properties")
});

fn open_card(panel: Panel) {
    match panel {
        Panel::Element => *ELEMENT_OPEN.write() = true,
        Panel::Layers => *LAYERS_OPEN.write() = true,
    }
}

fn set_panel_pin(panel: Panel, pinned: bool) {
    crate::storage::write_setting(panel.id(), if pinned { "1" } else { "0" });
    PANEL_PINS.write()[panel as usize] = pinned;
    if pinned {
        open_card(panel);
    }
}

pub(crate) fn toggle_layers() {
    let open = *LAYERS_OPEN.peek();
    *LAYERS_OPEN.write() = !open;
}

pub(crate) fn drawer_has_panels(mode: crate::layout::LayoutMode) -> bool {
    !mode.inspector_docked()
        && (dock_occupied(Location::Right)
            || (!mode.rail_docked() && dock_occupied(Location::Left)))
}

fn in_drawer(panel: Panel, mode: crate::layout::LayoutMode) -> bool {
    match panel.location() {
        Location::Right => !mode.inspector_docked(),
        Location::Left => !mode.rail_docked(),
        _ => false,
    }
}

fn card_is_open(panel: Panel) -> bool {
    match panel {
        Panel::Element => ELEMENT_OPEN(),
        Panel::Layers => LAYERS_OPEN(),
    }
}

/// Open or collapse the entire right dock from the canvas edge.
#[component]
pub(crate) fn RightDockToggle() -> Element {
    let open = crate::panels_open();
    let label = if open {
        "Collapse right dock"
    } else {
        "Expand right dock"
    };
    rsx! {
        button {
            class: "icon-button right-dock-toggle",
            r#type: "button",
            "aria-label": label,
            "aria-expanded": "{open}",
            "aria-controls": if open { Some("right-design-dock") } else { None },
            title: label,
            onclick: move |_| {
                if crate::panels_open() {
                    *crate::PANELS_OPEN.write() = false;
                } else {
                    let cards = Panel::ALL.into_iter().filter(|panel| panel.location() == Location::Right);
                    if !cards.clone().any(card_is_open) {
                        cards.for_each(open_card);
                    }
                    *crate::PANELS_OPEN.write() = true;
                }
            },
            if open { ChevronRight {} } else { ChevronLeft {} }
        }
    }
}

/// Reach each card even when all cards have been moved off the right edge.
#[component]
pub(crate) fn PanelsMenu() -> Element {
    let mut expanded = use_signal(|| false);
    let right_open = crate::panels_open()
        && crate::layout::current().inspector_docked()
        && dock_occupied(Location::Right);
    rsx! {
        div {
            class: "design-panels-menu",
            onkeydown: move |event| {
                if expanded() && event.key() == Key::Escape {
                    event.stop_propagation();
                    expanded.set(false);
                    crate::library_panel::focus_after_render("design-panels-trigger");
                }
            },
            button {
                id: "design-panels-trigger", class: "panels-trigger",
                r#type: "button", "aria-expanded": "{expanded()}",
                aria_controls: "design-panels-choices",
                onclick: move |_| expanded.toggle(),
                "Panels"
            }
            div { id: "design-panels-choices", class: "design-panels-choices", hidden: !expanded(),
                for panel in Panel::ALL {
                    button {
                        r#type: "button",
                        onclick: move |_| {
                            expanded.set(false);
                            open_card(panel);
                            panel_dock::reveal_location(panel.location());
                            if !in_drawer(panel, crate::layout::current()) {
                                crate::library_panel::focus_after_render(&format!("dock-options-{}", panel.id()));
                            }
                        },
                        {panel.title()}
                    }
                }
                if right_open {
                    button {
                        r#type: "button",
                        onclick: move |_| {
                            expanded.set(false);
                            *crate::PANELS_OPEN.write() = false;
                            crate::library_panel::focus_after_render("design-panels-trigger");
                        },
                        "Hide right panels"
                    }
                }
            }
        }
    }
}

/// Open the eligible cards when all cards in the requested drawer are folded.
pub(crate) fn open_overlay(which: &'static str) {
    if which == "panels" {
        let mode = crate::layout::current();
        let cards = Panel::ALL.into_iter().filter(|p| in_drawer(*p, mode));
        if cards.clone().next().is_none() {
            return;
        }
        if !cards.clone().any(card_is_open) {
            cards.for_each(open_card);
        }
    }
    *OVERLAY_PANEL.write() = Some(which);
}

pub(crate) fn close_overlay() {
    *OVERLAY_PANEL.write() = None;
}

/// Reveal the new element on the canvas after inserting from a tool sheet.
pub(crate) fn finish_rail_insert() {
    if *OVERLAY_PANEL.peek() == Some("rail") {
        close_overlay();
        crate::focus_design_tab();
    }
}

fn rail_icon(id: &str) -> Element {
    if id == "templates" {
        rsx! { Folder {} }
    } else {
        rsx! { Hash {} }
    }
}

/// The two tool groups are shared by the dock and the Tools drawer.
#[component]
fn RailToolList(
    editor: Signal<Editor>,
    selected: Signal<Option<usize>>,
    #[props(default = false)] in_sheet: bool,
) -> Element {
    use crate::rail_layout as layout;
    let mut customize = use_signal(|| false);
    let mut dragging = use_signal(|| None::<String>);
    let order = layout::ORDER();
    rsx! {
        // One list in two groups. Every tool is always on the rail: the groups
        // take the height their tiles need and the rail scrolls as a whole in a
        // short window, so no tile can be squeezed out of sight. Customize only changes the order.
        nav {
            id: "design-rail-layout", class: "rail grouped-rail",
            "aria-label": "Tools",
            for (section, tiles) in order.iter().enumerate() {
                div {
                    class: "rail-section",
                    role: "group", "aria-label": if section == 0 { "Upper tools" } else { "Lower tools" },
                    ondragover: move |event| {
                        if dragging.peek().is_some() { event.prevent_default(); event.stop_propagation(); }
                    },
                    ondrop: move |event| {
                        if let Some(id) = dragging.take() {
                            event.prevent_default();
                            event.stop_propagation();
                            layout::move_tile(&id, section, None);
                        }
                    },
                    for (position, id) in tiles.iter().enumerate() {
                        {
                            let source_id = id.clone();
                            let target_id = id.clone();
                            let move_id = id.clone();
                            let before = position.checked_sub(1).and_then(|i| tiles.get(i)).cloned();
                            let after = tiles.get(position + 2).cloned();
                            let has_next = position + 1 < tiles.len();
                            rsx! {
                                div {
                                    key: "{id}", class: "rail-tile",
                                    draggable: "{customize()}",
                                    ondragstart: move |event| {
                                        if customize() { dragging.set(Some(source_id.clone())); }
                                        else { event.prevent_default(); }
                                    },
                                    ondragend: move |_| dragging.set(None),
                                    ondragover: move |event| {
                                        if dragging.peek().is_some() { event.prevent_default(); event.stop_propagation(); }
                                    },
                                    ondrop: move |event| {
                                        if let Some(id) = dragging.take() {
                                            event.prevent_default();
                                            event.stop_propagation();
                                            layout::move_tile(&id, section, Some(&target_id));
                                        }
                                    },
                                    RailTile { id: id.clone(), editor, selected, in_sheet }
                                    if customize() {
                                        select {
                                            id: "move-{move_id}",
                                            "aria-label": "Move {rail_tile_label(&move_id)}",
                                            value: "",
                                            onchange: move |event| {
                                                match event.value().as_str() {
                                                    "up" => layout::move_tile(&move_id, section, before.as_deref()),
                                                    "down" => layout::move_tile(&move_id, section, after.as_deref()),
                                                    "other" => layout::move_tile(&move_id, 1 - section, None),
                                                    _ => return,
                                                }
                                                crate::library_panel::focus_after_render(&format!("move-{move_id}"));
                                            },
                                            option { value: "", "Move…" }
                                            option { value: "up", disabled: position == 0, "Up" }
                                            option { value: "down", disabled: !has_next, "Down" }
                                            option { value: "other", "Other section" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            button {
                class: "rail-customize small",
                r#type: "button",
                "aria-pressed": "{customize()}",
                onclick: move |_| customize.toggle(),
                if customize() { "Done" } else { "Customize" }
            }
        }
    }
}

fn rail_tile_label(id: &str) -> &'static str {
    match id {
        "rail-home" => "Home",
        "rail-templates" => "Templates",
        "rail-panel-variables" => "Variables",
        "rail-insert-image" => "Image",
        "rail-icon-library" => "Icon Library",
        "rail-shapes" => "Shapes",
        _ => crate::palette::KINDS
            .iter()
            .find(|(_, _, slug)| id.strip_prefix("rail-insert-") == Some(*slug))
            .map_or("Tool", |(_, label, _)| *label),
    }
}

/// Preserve the identity, label, icon and action of each existing rail tile.
#[component]
fn RailTile(
    id: String,
    editor: Signal<Editor>,
    selected: Signal<Option<usize>>,
    in_sheet: bool,
) -> Element {
    let label = rail_tile_label(&id);
    let tool = crate::palette::KINDS
        .iter()
        .find(|(_, _, slug)| id.strip_prefix("rail-insert-") == Some(*slug))
        .map(|(kind, _, _)| *kind);
    let flyout = match id.as_str() {
        "rail-templates" => Some("templates"),
        "rail-panel-variables" => Some("variables"),
        "rail-icon-library" => Some("icons"),
        "rail-shapes" => Some("shapes"),
        _ => None,
    };
    let expanded = flyout.map(|id| RAIL_OPEN() && OPEN_FLYOUTS().contains(&id));
    let icon = if let Some(kind) = tool {
        crate::ui::icons::tool_icon(crate::palette::kind_icon(kind))
    } else {
        match id.as_str() {
            "rail-home" => rsx! { Home {} },
            "rail-insert-image" => crate::ui::icons::tool_icon(crate::ui::icons::ToolIcon::Image),
            "rail-icon-library" => {
                crate::ui::icons::tool_icon(crate::ui::icons::ToolIcon::IconLibrary)
            }
            "rail-shapes" => crate::ui::icons::tool_icon(crate::ui::icons::ToolIcon::Rect),
            _ => rail_icon(flyout.unwrap_or_default()),
        }
    };
    rsx! {
        button {
            id: "{id}", class: if expanded == Some(true) { "rail-tool active" } else { "rail-tool" },
            r#type: "button", "aria-label": "{label}", title: "{label}",
            "aria-expanded": expanded.map(|value| value.to_string()),
            onclick: move |_| {
                if let Some(id) = flyout {
                    toggle_flyout(id);
                    return;
                }
                if in_sheet { close_overlay(); }
                if let Some(kind) = tool {
                    crate::palette::insert(editor, selected, kind);
                } else {
                    match id.as_str() {
                        "rail-home" => crate::welcome::open_welcome(),
                        "rail-insert-image" => *crate::label_images::PICKER.write() = Some(crate::label_images::Picker::Image),
                        _ => {}
                    }
                }
            },
            span { class: "rail-icon", {icon} }
            span { class: "rail-label", "{label}" }
        }
    }
}

#[component]
fn ShapesFlyout(editor: Signal<Editor>, selected: Signal<Option<usize>>) -> Element {
    use crate::palette::{self, Kind};
    rsx! {
        div { class: "label-icon-grid rail-icon-grid", role: "group", "aria-label": "Editable shapes",
            for (kind, name) in [(Kind::Rect, "Rectangle"), (Kind::Ellipse, "Ellipse"), (Kind::Line, "Line")] {
                button {
                    key: "{name}",
                    r#type: "button",
                    onclick: move |_| {
                        palette::insert(editor, selected, kind);
                        finish_rail_insert();
                    },
                    {crate::ui::icons::tool_icon(palette::kind_icon(kind))}
                    span { "{name}" }
                }
            }
        }
        div { class: "rail-shape-symbols", role: "group", "aria-label": "Arrows and symbols",
            p { "Arrows and symbols" }
            crate::label_images::SuggestedIcons { editor, selected, shapes: true }
        }
    }
}

/// A flyout with independent pin and collapse controls.
#[component]
fn Flyout(
    id: &'static str,
    title: String,
    on_close: EventHandler<()>,
    children: Element,
) -> Element {
    let pinned = RAIL_PINS().contains(&id);
    rsx! {
        section { class: "flyout", "aria-labelledby": "{id}-flyout-title",
            header { class: "flyout-head",
                h2 { id: "{id}-flyout-title", "{title}" }
                button { class: "pin", r#type: "button", "aria-label": "Pin {title} open at startup", "aria-pressed": "{pinned}", onclick: move |_| toggle_rail_pin(id), if pinned { "Pinned" } else { "Pin" } }
                button {
                    class: "flyout-collapse",
                    r#type: "button",
                    "aria-expanded": "true",
                    "aria-controls": "{id}-flyout-body",
                    "aria-label": "Hide {title}",
                    title: "Hide {title}",
                    onclick: move |_| on_close.call(()),
                    ChevronLeft {}
                }
            }
            div { id: "{id}-flyout-body", class: "flyout-body", {children} }
        }
    }
}

fn open_flyouts(
    editor: Signal<Editor>,
    selected: Signal<Option<usize>>,
    on_templates: EventHandler<()>,
) -> Vec<(&'static str, &'static str, Element)> {
    let open = OPEN_FLYOUTS();
    FLYOUTS
        .iter()
        .copied()
        .filter(|(id, _)| open.contains(id))
        .map(|(id, title)| {
            let body = match id {
                "shapes" => rsx! { ShapesFlyout { editor, selected } },
                "icons" => rsx! { crate::label_images::SuggestedIcons { editor, selected } },
                "templates" => {
                    rsx! { crate::library_panel::QuickTemplates { editor, selected, on_templates } }
                }
                _ => rsx! { VariableTable { id_prefix: "rail-variables", editor, selected } },
            };
            (id, title, body)
        })
        .collect()
}

/// The rail and its pinned flyout stack (the docked left zone).
#[component]
pub(crate) fn RailZone(
    editor: Signal<Editor>,
    selected: Signal<Option<usize>>,
    on_templates: EventHandler<()>,
    #[props(default)] dock: Option<Element>,
) -> Element {
    let open = RAIL_OPEN();
    let flyouts = open_flyouts(editor, selected, on_templates);
    let show_flyouts = open && !flyouts.is_empty();
    rsx! {
        div { class: "left-zone",
            RailToolList { editor, selected }
            if show_flyouts || dock.is_some() {
                div { class: "left-details",
                    if show_flyouts {
                        div { id: "flyout-stack", class: "flyout-stack",
                            for (id, title, body) in flyouts {
                                Flyout {
                                    key: "{id}",
                                    id,
                                    title,
                                    on_close: move |_| toggle_flyout(id),
                                    {body}
                                }
                            }
                        }
                    }
                    {dock}
                }
            }
        }
    }
}

/// The rail and flyouts inside a narrow screen's sheet (the sheet itself closes).
#[component]
fn RailSheet(
    editor: Signal<Editor>,
    selected: Signal<Option<usize>>,
    on_templates: EventHandler<()>,
) -> Element {
    let flyouts = open_flyouts(editor, selected, on_templates);
    rsx! {
        div { class: "rail-sheet",
            RailToolList { editor, selected, in_sheet: true }
            if !flyouts.is_empty() {
                div { id: "flyout-stack", class: "flyout-stack",
                    for (id, title, body) in flyouts {
                        Flyout {
                            key: "{id}",
                            id,
                            title,
                            on_close: move |_| toggle_flyout(id),
                            {body}
                        }
                    }
                }
            }
        }
    }
}

/// Each card has one owner and can mount in exactly one dock.
#[component]
fn DockCard(
    panel: Panel,
    editor: Signal<Editor>,
    selected: Signal<Option<usize>>,
    draft: Signal<String>,
    view: Memo<PreviewView>,
    drawer: bool,
) -> Element {
    let title = panel.title();
    let open = card_is_open(panel);
    let id = panel.id();
    let mut options_open = use_signal(|| false);
    let pinned = PANEL_PINS()[panel as usize];
    rsx! {
        Card {
            id: panel.id(),
            title,
            side: match (drawer, panel.location()) {
                (true, _) | (_, Location::Floating) => PanelSide::Top,
                (_, Location::Left) => PanelSide::Left,
                (_, Location::Right) => PanelSide::Right,
                (_, Location::BottomLeft | Location::BottomRight) => PanelSide::Bottom,
            },
            collapsed: !open,
            on_toggle: move |_| match panel {
                Panel::Element => *ELEMENT_OPEN.write() = !open,
                Panel::Layers => toggle_layers(),
            },
            actions: rsx! {
                panel_dock::DragHandle { panel }
                button {
                    id: "dock-options-{id}",
                    class: "panel-toggle",
                    r#type: "button",
                    "aria-label": "{title} options",
                    "aria-expanded": "{options_open()}",
                    "aria-controls": options_open().then(|| format!("dock-options-body-{id}")),
                    title: "{title} options",
                    onclick: move |_| options_open.toggle(),
                    onkeydown: move |event| {
                        if options_open() && event.key() == Key::Escape {
                            event.stop_propagation();
                            options_open.set(false);
                        }
                    },
                    "⋯"
                }
            },
            options: rsx! {
                if options_open() {
                    div {
                        id: "dock-options-body-{id}",
                        class: "dock-options",
                        onkeydown: move |event| {
                            if event.key() == Key::Escape {
                                event.stop_propagation();
                                options_open.set(false);
                                crate::library_panel::focus_after_render(&format!("dock-options-{id}"));
                            }
                        },
                        panel_dock::Placement { panel }
                        crate::ui::field::CheckField {
                            id: "dock-pin-{id}",
                            label: "Open at startup",
                            checked: pinned,
                            on_toggle: move |pinned| set_panel_pin(panel, pinned),
                        }
                    }
                }
            },
            match panel {
                Panel::Element => rsx! {
                    ElementInspector { editor, selected, draft, view }
                },
                Panel::Layers => rsx! {
                    crate::layers_panel::LayersPanel { editor, selected }
                },
            }
        }
    }
}

pub(crate) fn dock_occupied(location: Location) -> bool {
    Panel::ALL
        .into_iter()
        .any(|panel| panel.location() == location)
}

#[component]
pub(crate) fn DockSlot(
    location: Location,
    editor: Signal<Editor>,
    selected: Signal<Option<usize>>,
    draft: Signal<String>,
    view: Memo<PreviewView>,
    #[props(default = false)] drawer: bool,
) -> Element {
    let mode = crate::layout::current();
    let panels: Vec<_> = Panel::ALL
        .into_iter()
        .filter(|panel| {
            if drawer {
                in_drawer(*panel, mode)
            } else {
                panel.location() == location
            }
        })
        .collect();
    if panels.is_empty() {
        return rsx! {};
    }
    let class = if location == Location::Right {
        "right-stack"
    } else {
        "dock-stack"
    };
    rsx! {
        div { class: "{class} dock-slot-{location.key()}",
            id: if location == Location::Right && !drawer { Some("right-design-dock") } else { None },
            for panel in panels {
                DockCard { key: "{panel.id()}", panel, editor, selected, draft, view, drawer }
            }
        }
    }
}

/// The Presets setup surface (S-00). The shell owns the capped page, the title
/// and the primary action; the library module replaces the body inside presets-mount.
#[component]
pub(crate) fn PresetsScreen(
    editor: Signal<Editor>,
    selected: Signal<Option<usize>>,
    library: Signal<(reyin_editor_core::store::UserLibrary, Option<String>)>,
    // Called after a setup is applied, so Presets hands it to Design.
    #[props(default)] on_use: Option<EventHandler<()>>,
) -> Element {
    let user_presets = use_memo(move || library.read().0.presets.clone());
    rsx! {
        section { class: "presets-page", "aria-labelledby": "presets-title",
            header { class: "presets-head",
                div {
                    h1 { id: "presets-title", class: "presets-title", "Templates" }
                    p { class: "presets-lead", "Start blank or pick a template. Click one to preview it." }
                }
                button {
                    class: "primary",
                    r#type: "button",
                    onclick: move |_| *crate::library_panel::BROWSE_OPEN.write() = true,
                    "Browse templates"
                }
            }
            // Mount point: the library module replaces this body with the setup surface
            // (blank sizes, recent and most-used setups, topics, Browse). The
            // existing library panel is the stand-in, so nothing is lost yet.
            div { id: "presets-mount", class: "presets-mount",
                crate::library_panel::LibraryPanel { editor, selected, extra: user_presets, library, on_use }
            }
        }
    }
}

/// The drawer/narrow sheet for the rail or the docked panels. Outside the zoomed
/// shell so its geometry is not scaled; Escape closes it from crate::App.
#[component]
pub(crate) fn OverlaySheet(
    editor: Signal<Editor>,
    selected: Signal<Option<usize>>,
    draft: Signal<String>,
    on_templates: EventHandler<()>,
) -> Element {
    // The sheet is mounted by App only while a panel is open (outside the zoomed
    // shell), so this component is mounted and unmounted with the state.
    let which = OVERLAY_PANEL().unwrap_or("rail");
    let title = if which == "rail" {
        "Tools"
    } else {
        "Docked panels"
    };
    let class = if which == "rail" {
        "sheet sheet-rail"
    } else {
        "sheet sheet-panels"
    };
    let view = crate::canvas::use_preview(editor);
    // A native <dialog> opened with showModal() gives the platform focus trap,
    // the inert page behind it and Escape (the cancel event). The sheet title is
    // the initial focus target; the opener gets focus back on teardown.
    use_effect(move || {
        let script = "const d = document.getElementById('overlay-sheet');
if (d && !d.open) { try { d.showModal(); } catch (e) { d.setAttribute('open', ''); } }
const h = document.getElementById('sheet-title');
if (h) { h.tabIndex = -1; h.focus(); }";
        let _ = document::eval(script);
    });
    use_drop(move || {
        let trigger = if which == "rail" {
            ".rail-trigger"
        } else {
            ".panels-trigger"
        };
        let script = format!(
            "const d = document.getElementById('overlay-sheet'); if (d && d.open) d.close();
const t = document.querySelector('{trigger}'); if (t) t.focus();"
        );
        let _ = document::eval(&script);
    });
    rsx! {
        dialog {
            id: "overlay-sheet",
            class: "{class}",
            "aria-labelledby": "sheet-title",
            oncancel: move |e| {
                e.prevent_default();
                close_overlay();
            },
            // The sheet is outside the App root, so it runs the editing
            // shortcuts itself (Escape stays with the dialog).
            onkeydown: move |e| {
                if e.key() != Key::Escape && *crate::menu_bar::DESIGN_OPEN.peek() {
                    actions::handle_key(&e, editor, selected);
                }
            },
            header { class: "sheet-head",
                h2 { id: "sheet-title", "{title}" }
                button {
                    class: "icon-button",
                    r#type: "button",
                    "aria-label": "Close",
                    onclick: move |_| close_overlay(),
                    Close {}
                }
            }
            div { class: "sheet-body",
                if which == "rail" {
                    RailSheet { editor, selected, on_templates }
                } else {
                    DockSlot { location: Location::Right, editor, selected, draft, view, drawer: true }
                    panel_dock::DropTargets {}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_former_inspector_pin_carries_over_to_element_properties() {
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        crate::storage::write_setting("element-properties", "");
        crate::storage::write_setting("inspector", "1");
        assert!(panel_pinned_in_storage("element-properties"));
        crate::storage::write_setting("element-properties", "0");
        assert!(
            !panel_pinned_in_storage("element-properties"),
            "an explicit choice wins"
        );
        crate::storage::write_setting("inspector", "");
        crate::storage::write_setting("element-properties", "");
    }

    #[test]
    fn the_rail_has_the_data_tool_and_pins_nothing_by_default() {
        let ids: Vec<&str> = FLYOUTS.iter().map(|(id, _)| *id).collect();
        assert_eq!(ids, ["shapes", "icons", "templates", "variables"]);
        // Label size and DPI have their single entry point in the toolbar now.
        assert!(!FLYOUTS.iter().any(|(id, _)| *id == "label"));
        // No "elements" flyout: the insert tools are the rail itself (UI-09).
        assert!(!FLYOUTS.iter().any(|(id, _)| *id == "elements"));
    }

    #[test]
    fn only_the_explicit_pin_setting_restores_left_details() {
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        crate::storage::write_setting(PINS_SETTING, "");
        crate::storage::write_setting("rail-open", "1");
        crate::storage::write_setting("rail-pins", "variables");
        assert!(load_pins().is_empty());
        crate::storage::write_setting(PINS_SETTING, "variables,templates,variables,unknown");
        assert_eq!(load_pins(), ["templates", "variables"]);
        for key in [PINS_SETTING, "rail-open", "rail-pins"] {
            crate::storage::write_setting(key, "");
        }
    }

    #[test]
    fn show_variables_opens_the_one_panel() {
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        fn reset() -> Element {
            reset_rail();
            close_overlay();
            rsx! { span { "reset" } }
        }
        fn app() -> Element {
            let editor = use_signal(|| Editor::new(crate::test_label_document(50_000, 30_000)));
            let selected = use_signal(|| None::<usize>);
            show_variables();
            assert!(load_pins().is_empty());
            rsx! { RailZone { editor, selected, on_templates: |_| {} } }
        }
        // Global signals need a runtime, including the reset.
        let mut reset_dom = VirtualDom::new(reset);
        reset_dom.rebuild_in_place();
        let mut dom = VirtualDom::new(app);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(
            html.contains("variable-new"),
            "the variables panel is reachable: {html}"
        );
        let mut reset_dom = VirtualDom::new(reset);
        reset_dom.rebuild_in_place();
    }

    #[test]
    fn the_entry_points_share_show_variables() {
        // Label properties no longer repeats the variables:
        // the rail, the menu and the text inspector are the ways in.
        for (name, source) in [
            ("menu", include_str!("menu_bar.rs")),
            ("text inspector", include_str!("inspector/text.rs")),
        ] {
            assert!(
                source.contains("show_variables()"),
                "{name} uses the shared way to show the variables panel"
            );
        }
    }

    #[test]
    fn the_sheet_is_a_native_dialog_with_the_right_stack_body() {
        fn app() -> Element {
            let editor = use_signal(|| Editor::new(crate::test_label_document(50_000, 30_000)));
            let selected = use_signal(|| None::<usize>);
            let draft = use_signal(String::new);
            let dpi = use_signal(|| None::<u16>);
            use_context_provider(move || crate::PrinterDpi(dpi));
            crate::layout::set_viewport_for_test(800.0);
            open_overlay("panels");
            rsx! { OverlaySheet { editor, selected, draft, on_templates: |_| {} } }
        }
        fn reset() -> Element {
            close_overlay();
            rsx! { span { "closed" } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
        // Leave the shared state closed for the other tests.
        let mut reset_dom = VirtualDom::new(reset);
        reset_dom.rebuild_to_vec();
        let html = dioxus_ssr::render(&dom);
        assert!(html.contains("Docked panels"));
        assert!(html.contains("element-properties-body"));
        assert!(!html.contains("inspector-body"));
        assert!(html.contains("layers-card-body"));
    }

    #[test]
    fn right_cards_leave_the_drawer_at_the_wide_breakpoint() {
        fn app() -> Element {
            use_hook(|| {
                assert!(in_drawer(Panel::Element, crate::layout::LayoutMode::Medium));
                assert!(!in_drawer(Panel::Element, crate::layout::LayoutMode::Wide));
                assert!(!drawer_has_panels(crate::layout::LayoutMode::Wide));
            });
            rsx! { span { "drawer" } }
        }
        VirtualDom::new(app).rebuild_in_place();
    }

    #[test]
    fn rail_and_dock_cards_mount() {
        fn app() -> Element {
            let editor = use_signal(|| Editor::new(crate::test_label_document(50_000, 30_000)));
            let selected = use_signal(|| None::<usize>);
            let draft = use_signal(String::new);
            let view = crate::canvas::use_preview(editor);
            rsx! {
                RailZone { editor, selected, on_templates: |_| {} }
                DockSlot { location: Location::Right, editor, selected, draft, view }
                PresetsScreen {
                    editor,
                    selected,
                    library: use_signal(crate::storage::load_library),
                }
                OverlaySheet { editor, selected, draft, on_templates: |_| {} }
            }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }
}
