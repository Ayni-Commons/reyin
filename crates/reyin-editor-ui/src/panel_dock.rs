//! Workspace placement is separate from panel expansion and startup pins.
use dioxus::prelude::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Panel {
    Element,
    Layers,
}

impl Panel {
    pub(crate) const ALL: [Self; 2] = [Self::Element, Self::Layers];

    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Element => "element-properties",
            Self::Layers => "layers-card",
        }
    }

    /// The fixed test name of the panel (`panel-` and [`Self::id`]).
    pub(crate) fn testid(self) -> &'static str {
        match self {
            Self::Element => "panel-element-properties",
            Self::Layers => "panel-layers-card",
        }
    }

    pub(crate) fn title(self) -> &'static str {
        match self {
            Self::Element => "Element Properties",
            Self::Layers => "Layers",
        }
    }

    pub(crate) fn location(self) -> Location {
        LOCATIONS()[self as usize]
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum Location {
    Left,
    #[default]
    Right,
    BottomLeft,
    BottomRight,
    Floating,
}

impl Location {
    const ALL: [Self; 5] = [
        Self::Left,
        Self::Right,
        Self::BottomLeft,
        Self::BottomRight,
        Self::Floating,
    ];

    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Right => "right",
            Self::BottomLeft => "bottom-left",
            Self::BottomRight => "bottom-right",
            Self::Floating => "floating",
        }
    }

    /// The fixed test name of the dock (`dock-` and [`Self::key`]).
    pub(crate) fn testid(self) -> &'static str {
        match self {
            Self::Left => "dock-left",
            Self::Right => "dock-right",
            Self::BottomLeft => "dock-bottom-left",
            Self::BottomRight => "dock-bottom-right",
            Self::Floating => "dock-floating",
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Left => "Left",
            Self::Right => "Right",
            Self::BottomLeft => "Bottom left",
            Self::BottomRight => "Bottom right",
            Self::Floating => "Floating",
        }
    }

    fn parse(value: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|slot| slot.key() == value)
            .unwrap_or_default()
    }
}

const SETTING: &str = "design-panel-locations";
static LOCATIONS: GlobalSignal<[Location; 2]> = Signal::global(load_locations);

fn load_locations() -> [Location; 2] {
    let saved = crate::storage::read_setting(SETTING).unwrap_or_default();
    parse_locations(&saved)
}

fn parse_locations(saved: &str) -> [Location; 2] {
    let values = saved.split(',').collect::<Vec<_>>();
    // Three-slot saves have the former Inspector first.
    match values.as_slice() {
        [_, element, layers] | [element, layers] => {
            [element, layers].map(|value| Location::parse(value))
        }
        _ => [Location::Right; 2],
    }
}

pub(crate) fn pinned_right_at_startup() -> bool {
    let locations = load_locations();
    Panel::ALL.into_iter().any(|panel| {
        locations[panel as usize] == Location::Right
            && crate::shell::panel_pinned_in_storage(panel.id())
    })
}
static DRAG: GlobalSignal<Option<Panel>> = Signal::global(|| None);

pub(crate) fn end_drag() {
    *DRAG.write() = None;
}

pub(crate) fn reset() {
    *LOCATIONS.write() = [Location::Right; 2];
    crate::storage::write_setting(SETTING, "");
    crate::storage::write_setting(COLUMNS_SETTING, "2");
    *ONE_BOTTOM_COLUMN.write() = false;
    end_drag();
}

fn move_panel(panel: Panel, location: Location) {
    let mut slots = LOCATIONS();
    slots[panel as usize] = location;
    *LOCATIONS.write() = slots;
    crate::storage::write_setting(SETTING, &slots.map(Location::key).join(","));
    end_drag();
    reveal_location(location);
    if !uses_drawer(location) && crate::shell::OVERLAY_PANEL() == Some("panels") {
        crate::shell::close_overlay();
    }
    crate::library_panel::focus_after_render(&format!("dock-options-{}", panel.id()));
}

fn uses_drawer(location: Location) -> bool {
    let layout = crate::layout::current();
    (location == Location::Left && !layout.rail_docked())
        || (location == Location::Right && !layout.inspector_docked())
}

pub(crate) fn reveal_location(location: Location) {
    if location == Location::Right {
        *crate::PANELS_OPEN.write() = true;
    }
    if uses_drawer(location) {
        crate::shell::open_overlay("panels");
    }
}

const COLUMNS_SETTING: &str = "design-bottom-dock-columns";
pub(crate) static ONE_BOTTOM_COLUMN: GlobalSignal<bool> =
    Signal::global(|| crate::storage::read_setting(COLUMNS_SETTING).as_deref() == Some("1"));

#[component]
pub(crate) fn BottomColumns() -> Element {
    let single = ONE_BOTTOM_COLUMN();
    rsx! {
        button {
            class: "small dock-columns",
            r#type: "button",
            "aria-label": if single { "Use two columns in the bottom dock" } else { "Use one column in the bottom dock" },
            onclick: move |_| {
                *ONE_BOTTOM_COLUMN.write() = !single;
                crate::storage::write_setting(COLUMNS_SETTING, if single { "2" } else { "1" });
            },
            if single { "One column" } else { "Two columns" }
        }
    }
}

#[component]
pub(crate) fn DragHandle(panel: Panel) -> Element {
    let title = panel.title();
    let id = panel.id();
    use_drop(move || {
        if *DRAG.peek() == Some(panel) {
            end_drag();
        }
    });
    rsx! {
        span {
            id: "dock-handle-{id}",
            class: "dock-handle",
            aria_hidden: "true",
            title: "Drag {title} to dock",
            onmounted: move |_| {
                let mut events = crate::library_panel::watch_dock_handle(panel);
                spawn(async move {
                    while let Ok(event) = events.recv::<String>().await {
                        match event.as_str() {
                            "start" => *DRAG.write() = Some(panel),
                            "cancel" if *DRAG.peek() == Some(panel) => end_drag(),
                            _ if *DRAG.peek() == Some(panel) => {
                                if let Some(location) = Location::ALL.into_iter().find(|location| location.key() == event) {
                                    move_panel(panel, location);
                                }
                            }
                            _ => {}
                        }
                    }
                });
            },
            "⠿"
        }
    }
}

#[component]
pub(crate) fn Placement(panel: Panel) -> Element {
    let id = panel.id();
    rsx! {
        label { r#for: "dock-move-{id}", "Dock position" }
        select {
            id: "dock-move-{id}",
            class: "dock-move",
            value: panel.location().key(),
            onchange: move |event| move_panel(panel, Location::parse(&event.value())),
            for location in Location::ALL {
                option { value: location.key(), {location.title()} }
            }
        }
    }
}

#[component]
pub(crate) fn DropTargets() -> Element {
    if DRAG().is_none() {
        return rsx! {};
    }
    rsx! {
        div { class: "dock-targets", "aria-hidden": "true",
            for location in Location::ALL {
                div {
                    key: "{location.key()}",
                    class: "dock-target {location.key()}",
                    "data-dock-location": location.key(),
                    {location.title()}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moving_panels_persists_their_independent_slots() {
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        fn app() -> Element {
            use_hook(|| {
                crate::layout::set_viewport_for_test(1000.0);
                reset();
                move_panel(Panel::Element, Location::BottomLeft);
                move_panel(Panel::Layers, Location::BottomRight);
                assert_eq!(Panel::Element.location(), Location::BottomLeft);
                assert_eq!(Panel::Layers.location(), Location::BottomRight);
                assert_eq!(
                    crate::storage::read_setting(SETTING).as_deref(),
                    Some("bottom-left,bottom-right")
                );
                assert_eq!(crate::shell::OVERLAY_PANEL(), None);
                reset();
            });
            rsx! { span { "dock" } }
        }
        VirtualDom::new(app).rebuild_in_place();
    }

    #[test]
    fn stored_locations_round_trip_and_unknown_destinations_fall_back_to_right() {
        for location in Location::ALL {
            assert_eq!(Location::parse(location.key()), location);
        }
        assert_eq!(Location::parse(""), Location::Right);
        assert_eq!(Location::parse("unknown"), Location::Right);
        assert_eq!(
            parse_locations("left,bottom-left,floating"),
            [Location::BottomLeft, Location::Floating]
        );
        assert_eq!(
            parse_locations("left,right"),
            [Location::Left, Location::Right]
        );
    }
}
