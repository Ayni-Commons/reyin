//! What the Design toolbar shows: the one owner of the toolbar configuration.
//!
//! The core controls (the label size, the paper, Settings, the queue and Print)
//! are always on the bar and are not part of the configuration. The optional
//! items below can be turned on and off in Settings > Layout, and a compact mode
//! shows icons without their text. The order on the bar is fixed.
//!
//! The configuration is one small JSON setting with a version. Reading never
//! trusts the stored text: an unknown item is dropped, and a missing or wrong
//! version falls back to the defaults.
//!
//! When the bar has less room than its items need, optional items move into one
//! "More" menu by a fixed priority. The room is worked out here from the width
//! the layout reports, never measured by a script on the page.
use dioxus::prelude::*;

const SETTING: &str = "design-toolbar-config";
const VERSION: u64 = 1;
/// The section sizes an earlier build saved for the toolbar dividers, now gone.
const RETIRED_SIZES_SETTING: &str = "design-toolbar-section-sizes-v1";

/// One optional item of the Design toolbar, in the order of the bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Item {
    ViewSnap,
    ViewGrid,
    ViewGuides,
    ViewRulers,
    Zoom,
    ZoomActual,
    Panels,
    UndoRedo,
    Save,
    SaveTemplate,
    PrintTarget,
    Batch,
}

impl Item {
    /// Every optional item, in the order of the bar.
    pub(crate) const ALL: [Item; 12] = [
        Item::ViewSnap,
        Item::ViewGrid,
        Item::ViewGuides,
        Item::ViewRulers,
        Item::Zoom,
        Item::ZoomActual,
        Item::Panels,
        Item::UndoRedo,
        Item::Save,
        Item::SaveTemplate,
        Item::PrintTarget,
        Item::Batch,
    ];

    /// The stored id.
    pub(crate) fn id(self) -> &'static str {
        match self {
            Item::ViewSnap => "view-snap",
            Item::ViewGrid => "view-grid",
            Item::ViewGuides => "view-guides",
            Item::ViewRulers => "view-rulers",
            Item::Zoom => "zoom",
            Item::ZoomActual => "zoom-actual",
            Item::Panels => "panels",
            Item::UndoRedo => "undo-redo",
            Item::Save => "save",
            Item::SaveTemplate => "save-template",
            Item::PrintTarget => "print-target",
            Item::Batch => "batch",
        }
    }

    /// The canvas view tool (`palette::view_tool_items`) a view item shows.
    pub(crate) fn view_tool(self) -> Option<&'static str> {
        match self {
            Item::ViewSnap => Some("snap"),
            Item::ViewGrid => Some("grid"),
            Item::ViewGuides => Some("guides"),
            Item::ViewRulers => Some("rulers"),
            _ => None,
        }
    }

    fn from_id(id: &str) -> Option<Item> {
        Item::ALL.into_iter().find(|item| item.id() == id)
    }

    /// The name of its checkbox in Settings > Layout.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Item::ViewSnap => "Snap",
            Item::ViewGrid => "Grid",
            Item::ViewGuides => "Guides",
            Item::ViewRulers => "Rulers",
            Item::Zoom => "Zoom",
            Item::ZoomActual => "Actual size (1:1)",
            Item::Panels => "Panels menu",
            Item::UndoRedo => "Undo and Redo",
            Item::Save => "Save",
            Item::SaveTemplate => "Save as template",
            Item::PrintTarget => "Printer",
            Item::Batch => "Batch job",
        }
    }

    /// On in a new profile: the bar as it was before the configuration.
    fn default_on(self) -> bool {
        matches!(
            self,
            Item::ViewSnap
                | Item::ViewGrid
                | Item::ViewGuides
                | Item::ViewRulers
                | Item::Zoom
                | Item::ZoomActual
                | Item::Panels
        )
    }

    /// The room the item takes on the bar with the gap after it, in CSS pixels
    /// at 100% scale, with its text and in compact mode. Measured on the web
    /// build (a 36 px tool and a 4 px gap), with a margin where the text varies.
    fn width(self, compact: bool) -> f64 {
        let (full, icon) = match self {
            // The view tools already show icons only on the bar.
            Item::ViewSnap | Item::ViewGrid | Item::ViewGuides | Item::ViewRulers => (40.0, 40.0),
            // "Fit · 207%" between the two zoom buttons; longer percentages too.
            Item::Zoom => (180.0, 180.0),
            Item::ZoomActual => (40.0, 40.0),
            Item::Panels => (76.0, 76.0),
            Item::UndoRedo => (80.0, 80.0),
            Item::Save | Item::SaveTemplate | Item::Batch => (40.0, 40.0),
            // The printer name is cut at 18 characters.
            Item::PrintTarget => (190.0, 44.0),
        };
        if compact { icon } else { full }
    }

    /// The order in which items leave the bar for the More menu: lowest first.
    /// Zoom and Panels never move (below the docked-rail width the zoom is
    /// already a menu of its own). On a `narrow` bar (a phone, or a foldable
    /// closed) the rarely used view tools and 1:1 leave first, and Undo and
    /// Redo stay.
    fn collapse_rank(self, narrow: bool) -> Option<u8> {
        if narrow {
            return match self {
                Item::ViewRulers => Some(0),
                Item::ViewGuides => Some(1),
                Item::ViewGrid => Some(2),
                Item::ViewSnap => Some(3),
                Item::ZoomActual => Some(4),
                Item::Batch => Some(5),
                Item::PrintTarget => Some(6),
                Item::SaveTemplate => Some(7),
                Item::Save => Some(8),
                Item::UndoRedo | Item::Zoom | Item::Panels => None,
            };
        }
        match self {
            Item::Batch => Some(0),
            Item::PrintTarget => Some(1),
            Item::SaveTemplate => Some(2),
            Item::Save => Some(3),
            Item::UndoRedo => Some(4),
            Item::ViewRulers => Some(5),
            Item::ViewGuides => Some(6),
            Item::ViewGrid => Some(7),
            Item::ViewSnap => Some(8),
            Item::ZoomActual => Some(9),
            Item::Zoom | Item::Panels => None,
        }
    }
}

/// What the Design toolbar shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ToolbarConfig {
    /// Icons only: the text of the buttons and captions is hidden.
    pub(crate) compact: bool,
    /// The optional items that are on, in the order of the bar.
    items: Vec<Item>,
}

impl Default for ToolbarConfig {
    fn default() -> Self {
        Self {
            compact: false,
            items: Item::ALL.into_iter().filter(|i| i.default_on()).collect(),
        }
    }
}

impl ToolbarConfig {
    pub(crate) fn has(&self, item: Item) -> bool {
        self.items.contains(&item)
    }

    fn with(mut self, item: Item, on: bool) -> Self {
        self.items.retain(|i| *i != item);
        if on {
            self.items.push(item);
        }
        self.items = Item::ALL
            .into_iter()
            .filter(|i| self.items.contains(i))
            .collect();
        self
    }

    fn parse(text: &str) -> Self {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
            return Self::default();
        };
        if value.get("version").and_then(|v| v.as_u64()) != Some(VERSION) {
            return Self::default();
        }
        let Some(ids) = value.get("items").and_then(|v| v.as_array()) else {
            return Self::default();
        };
        let named: Vec<Item> = ids
            .iter()
            .filter_map(|id| id.as_str().and_then(Item::from_id))
            .collect();
        Self {
            compact: value.get("compact").and_then(|v| v.as_bool()) == Some(true),
            items: Item::ALL
                .into_iter()
                .filter(|i| named.contains(i))
                .collect(),
        }
    }

    fn to_json(&self) -> String {
        serde_json::json!({
            "version": VERSION,
            "compact": self.compact,
            "items": self.items.iter().map(|i| i.id()).collect::<Vec<_>>(),
        })
        .to_string()
    }

    /// Split the items that are on into those drawn on the bar and those in the
    /// More menu, for `room` CSS pixels of toolbar width. The core controls
    /// always stay; when the bar is short, the label button drops its "Label"
    /// caption first (its accessible name keeps the word).
    #[cfg(test)]
    pub(crate) fn split(&self, room: f64) -> Fit {
        self.split_for(room, false, true)
    }

    /// As `split`, for a bar whose zoom is its own small menu (`zoom_menu`,
    /// below the docked-rail width) and a host where Batch job may not be
    /// ready (then it takes no room and is in neither list).
    pub(crate) fn split_for(&self, room: f64, zoom_menu: bool, batch_ready: bool) -> Fit {
        let compact = self.compact;
        let width = |i: &Item| {
            if zoom_menu && *i == Item::Zoom {
                ZOOM_MENU_WIDTH
            } else {
                i.width(compact)
            }
        };
        let items: Vec<Item> = self
            .items
            .iter()
            .copied()
            .filter(|i| batch_ready || *i != Item::Batch)
            .collect();
        let full = core_width(self.compact);
        // Not even the core controls fit on one row: a narrow bar.
        let narrow = room < CORE_WIDTH - CAPTION_WIDTH;
        let needed = full + items.iter().map(width).sum::<f64>();
        let short_caption = self.compact || needed > room;
        let core = if short_caption {
            full.min(CORE_WIDTH - CAPTION_WIDTH)
        } else {
            full
        };
        let mut shown = items;
        let mut more = Vec::new();
        let used = |shown: &[Item], more: &[Item]| {
            core + shown.iter().map(width).sum::<f64>()
                + if more.is_empty() { 0.0 } else { MORE_WIDTH }
        };
        while used(&shown, &more) > room {
            let Some(at) = shown
                .iter()
                .enumerate()
                .filter_map(|(at, i)| i.collapse_rank(narrow).map(|rank| (rank, at)))
                .min()
                .map(|(_, at)| at)
            else {
                break;
            };
            more.push(shown.remove(at));
        }
        more.sort_by_key(|i| Item::ALL.iter().position(|a| a == i));
        let fits = used(&shown, &more) <= room;
        Fit {
            shown,
            more,
            short_caption,
            fits,
            narrow,
        }
    }
}

impl Fit {
    /// The bar's classes: `short-caption` hides the label caption, and
    /// `may-wrap` lets the bar wrap when even the fixed controls do not fit,
    /// and `narrow-bar` (then) shows the paper as its colour alone.
    pub(crate) fn bar_class(&self) -> &'static str {
        match (self.short_caption, self.fits, self.narrow) {
            (false, true, _) => "canvas-toolbar design-toolbar",
            (true, true, _) => "canvas-toolbar design-toolbar short-caption",
            (_, false, false) => "canvas-toolbar design-toolbar short-caption may-wrap",
            (_, false, true) => "canvas-toolbar design-toolbar short-caption may-wrap narrow-bar",
        }
    }
}

/// How the items fit on the bar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Fit {
    /// The optional items on the bar, in its order.
    pub(crate) shown: Vec<Item>,
    /// The optional items in the More menu, in the bar's order.
    pub(crate) more: Vec<Item>,
    /// The label button shows its size without the "Label" caption.
    pub(crate) short_caption: bool,
    /// Everything left fits on one row. When even the core controls, Zoom and
    /// Panels do not fit (a very narrow window), the bar may wrap rather than
    /// cut Print off.
    pub(crate) fits: bool,
    /// The bar has less room than the core controls need on one row.
    pub(crate) narrow: bool,
}

/// The zoom as its own small menu (below the docked-rail width) and its gap.
const ZOOM_MENU_WIDTH: f64 = 100.0;
/// The icon-only More button and its gap.
const MORE_WIDTH: f64 = 40.0;
/// The core controls with their gaps and the bar's padding: the label button
/// (220 px for "40 × 40 mm · 203 dpi", more for a longer size), the paper
/// button (89), Settings, the queue and Print (191) and 2 x 12 px padding.
const CORE_WIDTH: f64 = 560.0;
/// The label button's "Label" caption and its gap.
const CAPTION_WIDTH: f64 = 50.0;

fn core_width(compact: bool) -> f64 {
    if compact {
        CORE_WIDTH - CAPTION_WIDTH
    } else {
        CORE_WIDTH
    }
}

/// The configuration, read once at startup, which is also when the retired
/// divider sizes are cleared.
pub(crate) static CONFIG: GlobalSignal<ToolbarConfig> = Signal::global(|| {
    clear_retired_sizes();
    ToolbarConfig::parse(&crate::storage::read_setting(SETTING).unwrap_or_default())
});

/// The canvas view tool a view item shows, if it is one.
pub(crate) fn view_tool_id(item: Item) -> Option<&'static str> {
    item.view_tool()
}

/// Clear the retired divider sizes once: a stored value is blanked (the
/// storage's "unset"), and when nothing is stored nothing is written.
fn clear_retired_sizes() -> bool {
    if crate::storage::read_setting(RETIRED_SIZES_SETTING).is_none() {
        return false;
    }
    crate::storage::write_setting(RETIRED_SIZES_SETTING, "");
    true
}

fn store(config: ToolbarConfig) {
    crate::storage::write_setting(SETTING, &config.to_json());
    *CONFIG.write() = config;
}

/// Turn one optional item on or off.
pub(crate) fn set_item(item: Item, on: bool) {
    let next = CONFIG.peek().clone().with(item, on);
    store(next);
}

/// Turn the compact, icon-only mode on or off.
pub(crate) fn set_compact(on: bool) {
    let mut next = CONFIG.peek().clone();
    next.compact = on;
    store(next);
}

/// Back to the defaults (Reset layout).
pub(crate) fn reset() {
    crate::storage::write_setting(SETTING, "");
    *CONFIG.write() = ToolbarConfig::default();
}

/// The width the Design toolbar has, in CSS pixels at 100% scale, for an
/// effective window width. On the web the toolbar sits over the canvas, between
/// the rail and the docks; on the desktop it spans the window.
pub(crate) fn room(
    effective_width: f64,
    rail: bool,
    left_panel: Option<u32>,
    right_panel: Option<u32>,
    leading_buttons: u8,
) -> f64 {
    if cfg!(feature = "desktop") {
        return effective_width - 24.0;
    }
    let mut room = effective_width - EDGES;
    if rail {
        room -= RAIL_WIDTH;
    }
    // A side panel takes the width the person gave it, and the gap beside it.
    for width in [left_panel, right_panel].into_iter().flatten() {
        room -= f64::from(width) + PANEL_GAP;
    }
    room -= f64::from(leading_buttons) * MENU_BUTTON_WIDTH;
    room
}

/// What the columns beside the toolbar take, with the gaps between them, as
/// measured on the web build: the page edges, the rail (24 px in, 92 px wide)
/// and the gap beside each side panel. The panels are as wide as the person set
/// them (`panel_resize`, 240 px left and 340 px right by default), and the left
/// one holds the dock and every open flyout, Variables included.
const EDGES: f64 = 50.0;
const RAIL_WIDTH: f64 = 104.0;
const PANEL_GAP: f64 = 12.0;
/// Each text button the bar can start with: the web Menu button below the
/// full-header width, and Tools when the rail is not docked.
const MENU_BUTTON_WIDTH: f64 = 74.0;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_config_round_trips_and_drops_what_it_does_not_know() {
        let config = ToolbarConfig::default()
            .with(Item::Save, true)
            .with(Item::ViewGuides, false);
        let config = ToolbarConfig {
            compact: true,
            ..config
        };
        assert_eq!(ToolbarConfig::parse(&config.to_json()), config);
        let parsed = ToolbarConfig::parse(
            r#"{"version":1,"compact":false,"items":["batch","nonsense",7,"view-snap","batch"]}"#,
        );
        assert_eq!(parsed.items, [Item::ViewSnap, Item::Batch]);
        for bad in [
            "",
            "garbage",
            "[]",
            r#"{"items":["save"]}"#,
            r#"{"version":2,"items":["save"]}"#,
            r#"{"version":"1","items":["save"]}"#,
            r#"{"version":1}"#,
        ] {
            assert_eq!(ToolbarConfig::parse(bad), ToolbarConfig::default(), "{bad}");
        }
    }

    #[test]
    fn the_defaults_are_the_bar_as_it_was() {
        let config = ToolbarConfig::default();
        assert!(!config.compact);
        assert_eq!(
            config.items,
            [
                Item::ViewSnap,
                Item::ViewGrid,
                Item::ViewGuides,
                Item::ViewRulers,
                Item::Zoom,
                Item::ZoomActual,
                Item::Panels
            ]
        );
        let ids: Vec<_> = Item::ALL.iter().map(|i| i.id()).collect();
        assert_eq!(ids.len(), 12);
        assert!(ids.iter().all(|id| Item::from_id(id).is_some()));
    }

    #[test]
    fn items_move_to_more_by_priority_when_the_bar_is_short() {
        let all = Item::ALL
            .into_iter()
            .fold(ToolbarConfig::default(), |c, i| c.with(i, true));
        // Plenty of room: everything is on the bar, with its caption.
        let fit = all.split(5000.0);
        assert!(fit.fits);
        assert_eq!(
            (fit.shown, fit.more, fit.short_caption),
            (all.items.clone(), vec![], false)
        );
        // Less room: the caption goes first, then Batch, then the printer,
        // never Zoom or Panels.
        let fit = all.split(1300.0);
        assert!(fit.short_caption);
        assert!(fit.more.contains(&Item::Batch) && !fit.shown.contains(&Item::Batch));
        let fit = all.split(100.0);
        assert!(!fit.fits);
        assert!(fit.bar_class().contains(" may-wrap"), "{}", fit.bar_class());
        assert!(!all.split(5000.0).bar_class().contains("may-wrap"));
        // A zoom menu takes less room; Batch takes none where it is not ready.
        let tight = all.split_for(1200.0, false, true);
        let roomier = all.split_for(1200.0, true, false);
        assert!(
            roomier.more.len() < tight.more.len(),
            "{roomier:?} {tight:?}"
        );
        assert!(!roomier.shown.contains(&Item::Batch) && !roomier.more.contains(&Item::Batch));
        // On a narrow bar Undo and Redo stay with Zoom and Panels.
        assert_eq!(fit.shown, [Item::Zoom, Item::Panels, Item::UndoRedo]);
        assert_eq!(fit.more.len(), 9);
        // The More menu keeps the bar's order.
        assert_eq!(fit.more[0], Item::ViewSnap);
        // Compact mode needs less room.
        let compact = ToolbarConfig {
            compact: true,
            ..all.clone()
        };
        assert!(compact.split(1300.0).more.len() < all.split(1300.0).more.len());
    }

    #[test]
    fn the_default_bar_keeps_one_row_at_1440_with_the_right_dock_open() {
        if cfg!(feature = "desktop") {
            return;
        }
        let defaults = ToolbarConfig::default();
        // Measured on the web build at 1440 x 940: the bar is 934 px wide with
        // the rail and the right dock open, and 1286 px with the dock closed.
        let docked = room(1440.0, true, None, Some(340), 0);
        assert!((docked - 934.0).abs() < 1.0, "{docked}");
        assert!((room(1440.0, true, None, None, 0) - 1286.0).abs() < 1.0);
        // With the dock open the bar fits by dropping the caption and moving
        // Rulers and Guides into More; with it closed nothing moves.
        let fit = defaults.split(docked);
        assert!(fit.short_caption && fit.fits, "{fit:?}");
        assert_eq!(fit.more, [Item::ViewGuides, Item::ViewRulers]);
        let fit = defaults.split(room(1440.0, true, None, None, 0));
        assert!(!fit.short_caption && fit.more.is_empty(), "{fit:?}");
        // At 1000 px the web bar also starts with the Menu button (measured
        // 846 px wide with it): Print still fits.
        let narrow = room(1000.0, true, None, None, 1);
        assert!(narrow <= 846.0 - 66.0, "{narrow}");
        let fit = defaults.split(narrow);
        assert!(fit.more.len() >= 4, "{fit:?}");
    }

    #[test]
    fn an_open_side_panel_takes_its_own_width_from_the_bar() {
        if cfg!(feature = "desktop") {
            return;
        }
        let none = room(1280.0, true, None, None, 0);
        // The Variables panel in the left zone is as wide as the person set it.
        assert_eq!(none - room(1280.0, true, Some(240), None, 0), 252.0);
        assert_eq!(none - room(1280.0, true, Some(360), None, 0), 372.0);
        // With the panel open at 1280 the bar gets 874 px, and the one row that
        // holds Print is what the fit keeps: the core controls, Zoom and Panels.
        let open = room(1280.0, true, Some(240), None, 0);
        assert!((open - 874.0).abs() < 1.0, "{open}");
        let fit = ToolbarConfig::default().split_for(open, false, true);
        assert!(fit.fits && fit.shown.contains(&Item::Panels), "{fit:?}");
        // Both panels open at 1440 leave less than one row needs: the bar wraps
        // rather than cutting Print off.
        let both = room(1440.0, true, Some(240), Some(340), 0);
        let fit = ToolbarConfig::default().split_for(both, false, true);
        assert!(
            !fit.fits && fit.bar_class().ends_with(" may-wrap"),
            "{fit:?}"
        );
    }

    #[test]
    fn the_retired_divider_sizes_are_cleared_once_and_the_setters_persist() {
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        crate::storage::write_setting(RETIRED_SIZES_SETTING, "25,25,25,25");
        assert!(clear_retired_sizes());
        assert_eq!(crate::storage::read_setting(RETIRED_SIZES_SETTING), None);
        assert!(!clear_retired_sizes());
        fn app() -> Element {
            set_item(Item::Save, true);
            set_compact(true);
            rsx! {}
        }
        let mut dom = VirtualDom::new(app);
        dom.rebuild_in_place();
        let stored = crate::storage::read_setting(SETTING).expect("stored");
        let parsed = ToolbarConfig::parse(&stored);
        assert!(parsed.compact && parsed.has(Item::Save));
        fn reset_app() -> Element {
            reset();
            rsx! {}
        }
        let mut dom = VirtualDom::new(reset_app);
        dom.rebuild_in_place();
        assert_eq!(crate::storage::read_setting(SETTING), None);
    }

    #[test]
    fn a_narrow_bar_moves_the_rarely_used_items_first_and_keeps_undo() {
        let all = Item::ALL
            .into_iter()
            .fold(ToolbarConfig::default(), |c, i| c.with(i, true));
        let narrow_order = [
            Item::ViewRulers,
            Item::ViewGuides,
            Item::ViewGrid,
            Item::ViewSnap,
            Item::ZoomActual,
            Item::Batch,
            Item::PrintTarget,
            Item::SaveTemplate,
            Item::Save,
        ];
        let ranks: Vec<_> = narrow_order
            .iter()
            .map(|i| i.collapse_rank(true).expect("movable"))
            .collect();
        assert!(ranks.windows(2).all(|w| w[0] < w[1]), "{ranks:?}");
        for pinned in [Item::UndoRedo, Item::Zoom, Item::Panels] {
            assert_eq!(pinned.collapse_rank(true), None, "{pinned:?}");
        }
        // 375 px wide, the foldable closed: every item but the pinned ones is
        // in More, the paper is a colour alone, and the bar may wrap.
        let fit = all.split_for(room(375.0, false, None, None, 2), true, true);
        assert!(fit.narrow && fit.shown == [Item::Zoom, Item::Panels, Item::UndoRedo]);
        assert!(
            fit.bar_class().ends_with(" narrow-bar"),
            "{}",
            fit.bar_class()
        );
        // The default bar (no Undo) keeps Zoom and Panels, and the view tools
        // and 1:1 are all in More.
        let fit = ToolbarConfig::default().split_for(room(375.0, false, None, None, 2), true, true);
        assert_eq!(fit.shown, [Item::Zoom, Item::Panels]);
        assert_eq!(
            fit.more,
            [
                Item::ViewSnap,
                Item::ViewGrid,
                Item::ViewGuides,
                Item::ViewRulers,
                Item::ZoomActual
            ]
        );
    }

    #[test]
    fn the_priorities_at_wide_widths_do_not_change() {
        let all = Item::ALL
            .into_iter()
            .fold(ToolbarConfig::default(), |c, i| c.with(i, true));
        // At a width where the core controls fit, Undo still leaves after Save
        // and before the view tools, as before.
        let fit = all.split(900.0);
        assert!(!fit.narrow && fit.fits, "{fit:?}");
        assert!(!fit.shown.contains(&Item::Save));
        assert!(fit.more.contains(&Item::Save));
        assert!(Item::UndoRedo.collapse_rank(false) < Item::ViewRulers.collapse_rank(false));
        assert!(!fit.bar_class().contains("narrow-bar"));
    }
}
