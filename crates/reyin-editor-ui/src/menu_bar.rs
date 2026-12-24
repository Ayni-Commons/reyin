//! The menu bar at the top of the editor: File, Edit, Insert, Arrange, View,
//! Printers, Automations, Settings and Help. The menus are plain data (`menus`)
//! so they can be tested; the component only draws them and runs the chosen
//! command through the same code as the buttons, shortcuts and right-click menu.

use crate::Tab;
use crate::actions::{self, Action, CLIPBOARD};
use crate::fold;
use crate::palette::{self, Kind};
use crate::ui::menu::{MenuEntry, MenuList, MenuRow};
use dioxus::prelude::*;
use reyin_editor_core::screens::Capabilities;
use reyin_editor_core::{Editor, LayerMove};

/// What a menu item does.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Cmd {
    /// Start a new, empty untitled label (File > New).
    New,
    Save,
    Open,
    /// Save the label as a template in the user's own library.
    SaveTemplate,
    BrowsePresets,
    Do(Action),
    Insert(Kind),
    Zoom(u32),
    GoPresets,
    OpenLabelProperties,
    ExpandAll,
    CollapseAll,
    SetupPrinter,
    /// Open Settings on its Printers section (the printers used so far).
    ManagePrinters,
    OpenSettings,
    GoPrint,
    PrintTest,
    FollowPrinter,
    EditVariables,
    ResetLayout,
    Rename,
    Shortcuts,
    About,
    /// Show the Welcome screen again (Help > Welcome, File > Home).
    Welcome,
    /// Toggle snapping to guides and the grid.
    ToggleSnap,
    /// Cycle the snap grid: off, 1 mm, 5 mm.
    ToggleGrid,
    /// Show or hide the user guides.
    ToggleGuides,
    /// Show or hide the mm rulers.
    ToggleRulers,
    /// Add a horizontal guide through the label centre.
    AddGuideH,
    /// Add a vertical guide through the label centre.
    AddGuideV,
    /// Open the Batch workspace (native build).
    #[cfg(feature = "native-api")]
    GoBatch,
    /// Open the Automations workspace (native build).
    #[cfg(feature = "native-api")]
    GoAutomations,
    /// The list of recent batches (native build); empty until a batch has run.
    #[cfg(feature = "native-api")]
    RecentBatches,
}

/// A menu entry.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Item {
    Entry {
        label: &'static str,
        hint: &'static str,
        cmd: Cmd,
    },
    Sep,
}

/// A titled menu.
pub(crate) struct Menu {
    pub(crate) title: &'static str,
    pub(crate) items: Vec<Item>,
}

/// A shortcut hint that only exists in the desktop build (it comes from the system menu).
const fn desktop_hint(hint: &'static str) -> &'static str {
    if cfg!(feature = "desktop") { hint } else { "" }
}

/// Element Cut, Copy and Paste: Alt as well on the desktop (the plain keys belong to text fields).
const fn clipboard_hint(key: &'static str) -> &'static str {
    match (cfg!(feature = "desktop"), key.as_bytes()[0]) {
        (true, b'X') => cmd_hint!("Alt+", "+X"),
        (true, b'C') => cmd_hint!("Alt+", "+C"),
        (true, _) => cmd_hint!("Alt+", "+V"),
        (false, b'X') => cmd_hint!("", "+X"),
        (false, b'C') => cmd_hint!("", "+C"),
        (false, _) => cmd_hint!("", "+V"),
    }
}

const fn e(label: &'static str, hint: &'static str, cmd: Cmd) -> Item {
    Item::Entry { label, hint, cmd }
}

/// Every menu of the web build, in bar order.
#[cfg(test)]
pub(crate) fn menus() -> Vec<Menu> {
    menus_for(&Capabilities::web())
}

/// The menus the running build shows: the web menus plus the entries of the batch and
/// automation workspaces that `capabilities` allow (none for the web build).
pub(crate) fn menus_shown() -> Vec<Menu> {
    #[cfg(feature = "native-api")]
    {
        menus_for(&crate::screens::state::menu_capabilities())
    }
    #[cfg(not(feature = "native-api"))]
    {
        menus_for(&Capabilities::web())
    }
}

/// Every menu, in bar order, with the entries `capabilities` allow.
pub(crate) fn menus_for(capabilities: &Capabilities) -> Vec<Menu> {
    let mut menus = base_menus();
    add_workspace_entries(&mut menus, capabilities);
    menus
}

/// The entries of the batch and automation workspaces (UI plan sections 2 and 3, mockup P-30).
/// With the web capabilities the entry list is empty and the menus stay as they are.
#[cfg(feature = "native-api")]
fn add_workspace_entries(menus: &mut [Menu], capabilities: &Capabilities) {
    use reyin_editor_core::screens::{EntryKind, Surface, entry_points};
    let list = entry_points(capabilities);
    let find = |menus: &mut [Menu], title: &str| menus.iter().position(|m| m.title == title);
    let has = |kind: EntryKind| list.iter().find(|e| e.kind == kind).map(|e| e.label);
    // File: after "Browse templates", before the separator that precedes Print.
    if let (Some(batch), Some(recent), Some(at)) = (
        has(EntryKind::FileMenu),
        has(EntryKind::RecentBatches),
        find(menus, "File"),
    ) {
        let items = &mut menus[at].items;
        if let Some(i) = items.iter().position(|i| {
            matches!(
                i,
                Item::Entry {
                    cmd: Cmd::BrowsePresets,
                    ..
                }
            )
        }) {
            items.insert(i + 1, e(recent, "", Cmd::RecentBatches));
            items.insert(i + 1, e(batch, "", Cmd::GoBatch));
        }
    }
    // Printers: at the end, after a separator.
    if let (Some(label), Some(at)) = (has(EntryKind::PrintMenu), find(menus, "Printers")) {
        menus[at]
            .items
            .extend([Item::Sep, e(label, "", Cmd::GoBatch)]);
    }
    // Automations: the workspace first, then the existing variable entries.
    if has(EntryKind::AutomationsMenu).is_some()
        && capabilities.has(Surface::Automations)
        && let Some(at) = find(menus, "Automations")
    {
        menus[at].items.splice(
            0..0,
            [
                e("Flows and runs\u{2026}", "", Cmd::GoAutomations),
                Item::Sep,
            ],
        );
    }
}

#[cfg(not(feature = "native-api"))]
fn add_workspace_entries(_menus: &mut [Menu], _capabilities: &Capabilities) {}

/// The title of the menu that holds Edit variables, Insert a counter and Insert a date. In the
/// desktop app it is the Automations menu (flows come first); the browser has no flows, and
/// "Automations" there would name counters and dates, so it says what the menu holds.
pub(crate) const fn variables_menu_title() -> &'static str {
    if cfg!(feature = "native-api") {
        "Automations"
    } else {
        "Label data"
    }
}

/// The menus every build has.
fn base_menus() -> Vec<Menu> {
    use Action::*;
    let insert: Vec<Item> = palette::KINDS
        .iter()
        .map(|(k, name, _)| e(name, "", Cmd::Insert(*k)))
        .collect();
    let zooms = [
        (0, "Zoom: fit to window"),
        (crate::ZOOM_ACTUAL, "Zoom: actual size (1:1)"),
        (100, "Zoom: 100%"),
        (75, "Zoom: 75%"),
        (50, "Zoom: 50%"),
        (25, "Zoom: 25%"),
    ];
    let mut view: Vec<Item> = zooms
        .iter()
        .map(|(z, label)| e(label, "", Cmd::Zoom(*z)))
        .collect();
    view.extend([
        Item::Sep,
        e("Snap to guides and grid", "", Cmd::ToggleSnap),
        e("Grid: next step (off / 1 mm / 5 mm)", "", Cmd::ToggleGrid),
        e("Show guides", "", Cmd::ToggleGuides),
        e("Show rulers", "", Cmd::ToggleRulers),
        e("Add horizontal guide", "", Cmd::AddGuideH),
        e("Add vertical guide", "", Cmd::AddGuideV),
        Item::Sep,
        e("Templates", "", Cmd::GoPresets),
        Item::Sep,
        // One Layout group (UI-31): panels, sections and the reset live together.
        e("Label properties…", "", Cmd::OpenLabelProperties),
        e("Expand all sections", "", Cmd::ExpandAll),
        e("Collapse all sections", "", Cmd::CollapseAll),
        e(
            "Reset layout (collapse panels, expand sections)",
            "",
            Cmd::ResetLayout,
        ),
    ]);
    vec![
        Menu {
            title: "File",
            items: vec![
                e("New label", desktop_hint(cmd_hint!("", "+N")), Cmd::New),
                Item::Sep,
                e(
                    "Home",
                    desktop_hint(cmd_hint!("Shift+", "+H")),
                    Cmd::Welcome,
                ),
                Item::Sep,
                e("Save label", desktop_hint(cmd_hint!("", "+S")), Cmd::Save),
                e("Open label…", desktop_hint(cmd_hint!("", "+O")), Cmd::Open),
                Item::Sep,
                e("Save as template…", "", Cmd::SaveTemplate),
                e("Browse templates", "", Cmd::BrowsePresets),
                Item::Sep,
                e("Print…", "", Cmd::GoPrint),
                Item::Sep,
                // The one Settings entry: theme and interface scale live in its dialog.
                e("Settings…", "", Cmd::OpenSettings),
            ],
        },
        Menu {
            title: "Edit",
            items: vec![
                e("Undo", cmd_hint!("", "+Z"), Cmd::Do(Undo)),
                e("Redo", cmd_hint!("Shift+", "+Z"), Cmd::Do(Redo)),
                Item::Sep,
                e("Cut element", clipboard_hint("X"), Cmd::Do(Cut)),
                e("Copy element", clipboard_hint("C"), Cmd::Do(Copy)),
                e("Paste element", clipboard_hint("V"), Cmd::Do(Paste)),
                e("Duplicate element", cmd_hint!("", "+D"), Cmd::Do(Duplicate)),
                e("Delete element", "Del", Cmd::Do(Delete)),
                Item::Sep,
                e("Select nothing", "Esc", Cmd::Do(ClearSelection)),
            ],
        },
        Menu {
            title: "Insert",
            items: insert,
        },
        Menu {
            title: "Arrange",
            items: vec![
                e("Bring to front", "", Cmd::Do(Move(LayerMove::ToFront))),
                e("Forward", "", Cmd::Do(Move(LayerMove::Forward))),
                e("Backward", "", Cmd::Do(Move(LayerMove::Backward))),
                e("Send to back", "", Cmd::Do(Move(LayerMove::ToBack))),
                Item::Sep,
                e("Lock or unlock", "", Cmd::Do(ToggleLock)),
                e("Hide or show", "", Cmd::Do(ToggleHide)),
                e("Rename…", "", Cmd::Rename),
            ],
        },
        Menu {
            title: "View",
            items: view,
        },
        Menu {
            title: "Printers",
            items: vec![
                e("Printer setup…", "", Cmd::SetupPrinter),
                // A second way into one section of Settings, not a second
                // Settings entry: File > Settings… stays the only one.
                e("Manage printers…", "", Cmd::ManagePrinters),
                Item::Sep,
                e("Print a test label", "", Cmd::PrintTest),
                e("Use the printer's resolution", "", Cmd::FollowPrinter),
            ],
        },
        Menu {
            title: variables_menu_title(),
            items: vec![
                e("Edit variables…", "", Cmd::EditVariables),
                e("Insert a counter", "", Cmd::Insert(Kind::Counter)),
                e("Insert a date", "", Cmd::Insert(Kind::Date)),
            ],
        },
        Menu {
            title: "Help",
            items: vec![
                e("Welcome", "", Cmd::Welcome),
                e("Keyboard shortcuts", "", Cmd::Shortcuts),
                e("About reyin", "", Cmd::About),
            ],
        },
    ]
}

/// The system menu shortcut for a command, in muda's text form. Cut, Copy and Paste
/// for elements use Alt as well, because the plain keys belong to text fields.
#[cfg_attr(not(feature = "desktop"), allow(dead_code))]
pub(crate) fn accelerator(cmd: Cmd) -> Option<&'static str> {
    use Action::*;
    match cmd {
        Cmd::New => Some("CmdOrCtrl+N"),
        Cmd::Save => Some("CmdOrCtrl+S"),
        Cmd::Open => Some("CmdOrCtrl+O"),
        Cmd::Welcome => Some("Shift+CmdOrCtrl+H"),
        Cmd::Do(Undo) => Some("CmdOrCtrl+Z"),
        Cmd::Do(Redo) => Some("Shift+CmdOrCtrl+Z"),
        Cmd::Do(Cut) => Some("Alt+CmdOrCtrl+X"),
        Cmd::Do(Copy) => Some("Alt+CmdOrCtrl+C"),
        Cmd::Do(Paste) => Some("Alt+CmdOrCtrl+V"),
        Cmd::Do(Duplicate) => Some("CmdOrCtrl+D"),
        _ => None,
    }
}

/// What the menus need to know to grey items out.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Ctx {
    pub(crate) design: bool,
    pub(crate) has_selection: bool,
    pub(crate) can_paste: bool,
    pub(crate) can_modify: bool,
    pub(crate) at_top: bool,
    pub(crate) at_bottom: bool,
    /// The selected element is locked (read-only, D-06).
    pub(crate) locked: bool,
    /// There is a recent batch to list (native build; false in the web build).
    pub(crate) recent: bool,
}

/// Whether `cmd` can run now. A locked element can still be copied and
/// unlocked, but not hidden, renamed, duplicated, cut, deleted or reordered
/// (D-06: locked means read-only), so those menu rows are disabled rather than
/// silently doing nothing.
pub(crate) fn enabled(cmd: Cmd, c: Ctx) -> bool {
    let editable = c.design && c.has_selection && !c.locked;
    match cmd {
        Cmd::Do(Action::Paste) => c.design && c.can_paste,
        // Undo and Redo also serve text fields on the Print screen (see run_cmd).
        Cmd::Do(Action::Undo | Action::Redo) => true,
        Cmd::Do(Action::ClearSelection) => c.design,
        Cmd::Do(Action::Copy) => c.design && c.has_selection,
        Cmd::Do(Action::ToggleLock) => c.design && c.has_selection,
        // Locked elements are read-only until unlocked (D-06); a multi-selection
        // may still contain unlocked members, which can_modify reflects.
        Cmd::Do(Action::Cut | Action::Delete | Action::Duplicate) => c.design && c.can_modify,
        Cmd::ToggleSnap
        | Cmd::ToggleGrid
        | Cmd::ToggleGuides
        | Cmd::ToggleRulers
        | Cmd::AddGuideH
        | Cmd::AddGuideV => c.design,
        Cmd::Do(Action::Move(LayerMove::ToFront | LayerMove::Forward)) => editable && !c.at_top,
        Cmd::Do(Action::Move(LayerMove::Backward | LayerMove::ToBack)) => editable && !c.at_bottom,
        Cmd::Do(_) | Cmd::Rename => editable,
        Cmd::Insert(_) | Cmd::Zoom(_) | Cmd::FollowPrinter => c.design,
        Cmd::PrintTest => true,
        // On when a batch has not finished or this session finished one.
        #[cfg(feature = "native-api")]
        Cmd::RecentBatches => c.recent,
        _ => true,
    }
}

/// What a command that edits says when the Print or Presets screen is showing. The phone's menu
/// words it for a phone, which has no Design tab (`mobile_menu`).
pub(crate) const NEEDS_DESIGN: &str = "Open the Design tab to use this.";

/// Why `cmd` cannot run now, in words that say how to enable it; empty when it
/// can run. Shown as a tooltip on hover and on keyboard focus (UI-32).
pub(crate) fn disabled_reason(cmd: Cmd, c: Ctx) -> &'static str {
    if enabled(cmd, c) {
        return "";
    }
    match cmd {
        #[cfg(feature = "native-api")]
        Cmd::RecentBatches => "Batch printing is not ready yet.",
        Cmd::Do(Action::Paste) if c.design => "Copy or cut an element first.",
        Cmd::Do(Action::Move(LayerMove::ToFront | LayerMove::Forward))
            if c.design && c.has_selection && !c.locked =>
        {
            "This element is already in front."
        }
        Cmd::Do(Action::Move(LayerMove::Backward | LayerMove::ToBack))
            if c.design && c.has_selection && !c.locked =>
        {
            "This element is already at the back."
        }
        _ if !c.design => NEEDS_DESIGN,
        _ if !c.has_selection => "Select an element on the label first.",
        _ => "The element is locked. Unlock it first (Arrange, Lock or unlock).",
    }
}

/// Which toggles and choices are on, for the check marks (web menu, drawer and
/// system menu all read the same facts).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Checks {
    pub(crate) snap: bool,
    pub(crate) grid: bool,
    pub(crate) guides: bool,
    pub(crate) rulers: bool,
    /// The Zoom choice (0 = fit, else percent).
    pub(crate) zoom: u32,
}

impl Checks {
    /// The current state; call it while rendering so the menu follows changes.
    pub(crate) fn current() -> Self {
        let view = crate::canvas::snap::SNAP();
        Self {
            snap: view.enabled,
            grid: view.grid_mm != 0,
            guides: view.guides,
            rulers: view.rulers,
            zoom: ZOOM_CHOICE(),
        }
    }
}

/// Whether `cmd` is a toggle or a choice, so its item can show a check mark.
#[cfg_attr(not(feature = "desktop"), allow(dead_code))]
pub(crate) fn checkable(cmd: Cmd) -> bool {
    matches!(
        cmd,
        Cmd::ToggleSnap | Cmd::ToggleGrid | Cmd::ToggleGuides | Cmd::ToggleRulers | Cmd::Zoom(_)
    )
}

/// Whether the item for `cmd` carries a check mark.
pub(crate) fn checked(cmd: Cmd, k: Checks) -> bool {
    match cmd {
        Cmd::ToggleSnap => k.snap,
        Cmd::ToggleGrid => k.grid,
        Cmd::ToggleGuides => k.guides,
        Cmd::ToggleRulers => k.rulers,
        Cmd::Zoom(z) => z == k.zoom,
        _ => false,
    }
}

/// The applicability context the menu bar and the mobile drawer both read.
pub(crate) fn context(
    editor: Signal<Editor>,
    selected: Signal<Option<usize>>,
    tab: Signal<Tab>,
) -> Ctx {
    let a = actions::available(&editor.read(), &CLIPBOARD.read(), selected());
    let selected_indices = crate::canvas::selection::SELECTION.peek().indices();
    let can_modify = if selected_indices.is_empty() {
        a.can_modify
    } else {
        actions::canvas::can_modify_selection(&editor.read(), &selected_indices)
    };
    Ctx {
        design: tab() == Tab::Design,
        has_selection: a.has_target,
        can_paste: a.can_paste,
        can_modify,
        at_top: a.at_top,
        at_bottom: a.at_bottom,
        locked: a.locked,
        recent: recent_any(),
    }
}

/// Whether there is a recent batch to list.
pub(crate) fn recent_any() -> bool {
    #[cfg(feature = "native-api")]
    {
        crate::screens::state::recent_any()
    }
    #[cfg(not(feature = "native-api"))]
    {
        false
    }
}

/// The open menu's title, if any.
pub(crate) static OPEN_MENU: GlobalSignal<Option<&'static str>> = Signal::global(|| None);
/// Whether the Help dialog (keyboard shortcuts) is open. About reyin is a section of Settings.
pub(crate) static HELP: GlobalSignal<Option<&'static str>> = Signal::global(|| None);

/// The one value `HELP` holds while the Help dialog is open.
pub(crate) const HELP_SHORTCUTS: &str = "shortcuts";
/// Whether the Design screen is the one showing (kept in step by `App`).
pub(crate) static DESIGN_OPEN: GlobalSignal<bool> = Signal::global(|| true);
/// The Zoom choice of the Design screen (0 = fit, else percent), shared with the View menu.
pub(crate) static ZOOM_CHOICE: GlobalSignal<u32> = Signal::global(|| 0);

fn focus_menu_title(title: &'static str) {
    let _ = document::eval(&format!(
        "document.getElementById('menu-title-{title}')?.focus()"
    ));
}

/// The rows of one menu and, in parallel, the command of every row (None for a
/// separator). The two vectors are the same length, so the row index MenuList
/// reports always indexes the right command, even after separators.
pub(crate) fn menu_rows(menu: &Menu, ctx: Ctx, checks: Checks) -> (Vec<MenuRow>, Vec<Option<Cmd>>) {
    let mut rows = Vec::new();
    let mut cmds = Vec::new();
    for item in menu.items.iter().copied() {
        match item {
            Item::Sep => {
                rows.push(MenuRow::Separator);
                cmds.push(None);
            }
            Item::Entry { label, hint, cmd } => {
                rows.push(MenuRow::Entry(MenuEntry {
                    label,
                    hint,
                    reason: disabled_reason(cmd, ctx),
                    disabled: !enabled(cmd, ctx),
                    checked: checked(cmd, checks),
                }));
                cmds.push(Some(cmd));
            }
        }
    }
    debug_assert_eq!(rows.len(), cmds.len(), "one command slot per menu row");
    (rows, cmds)
}

/// The menu bar inside the page (the web build; the desktop build uses the system menu).
#[component]
pub fn MenuBar(
    editor: Signal<Editor>,
    selected: Signal<Option<usize>>,
    mut tab: Signal<Tab>,
    print_opened: Signal<bool>,
) -> Element {
    let open = OPEN_MENU();
    let ctx = context(editor, selected, tab);
    let checks = Checks::current();
    let run = move |cmd: Cmd| {
        *OPEN_MENU.write() = None;
        run_cmd(cmd, editor, selected, tab, print_opened);
    };
    // The rows and each entry's command are computed together, so a row index
    // reported by the shared MenuList always maps to the right command.
    let data: Vec<(Menu, Vec<MenuRow>, Vec<Option<Cmd>>)> = menus_shown()
        .into_iter()
        .map(|menu| {
            let (rows, cmds) = menu_rows(&menu, ctx, checks);
            (menu, rows, cmds)
        })
        .collect();
    rsx! {
        nav { class: "menubar", role: "menubar", "aria-label": "Menus",
            for (menu, rows, cmds) in data {
                div { key: "{menu.title}", class: "menu-wrap",
                    button {
                        id: "menu-title-{menu.title}",
                        class: if open == Some(menu.title) { "menu-title open" } else { "menu-title" },
                        r#type: "button",
                        role: "menuitem",
                        "aria-haspopup": "true",
                        "aria-expanded": "{open == Some(menu.title)}",
                        onclick: move |_| {
                            let next = if *OPEN_MENU.peek() == Some(menu.title) { None } else { Some(menu.title) };
                            *actions::MENU.write() = None;
                            *OPEN_MENU.write() = next;
                        },
                        // Moving along the bar while a menu is open switches menus.
                        onmouseenter: move |_| if OPEN_MENU.peek().is_some() { *OPEN_MENU.write() = Some(menu.title) },
                        "{menu.title}"
                    }
                    if open == Some(menu.title) {
                        div { class: "dropdown",
                            MenuList {
                                id: menu.title,
                                label: menu.title,
                                rows,
                                on_pick: move |row: usize| {
                                    if let Some(Some(cmd)) = cmds.get(row) {
                                        focus_menu_title(menu.title);
                                        run(*cmd);
                                    }
                                },
                                on_close: move |_| {
                                    *OPEN_MENU.write() = None;
                                    focus_menu_title(menu.title);
                                },
                            }
                        }
                    }
                }
            }
        }
        if open.is_some() {
            div {
                class: "menu-backdrop",
                onmousedown: move |e| { e.prevent_default(); *OPEN_MENU.write() = None; },
            }
        }
    }
}

/// Do what a menu item says.
pub(crate) fn run_cmd(
    cmd: Cmd,
    mut editor: Signal<Editor>,
    mut selected: Signal<Option<usize>>,
    mut tab: Signal<Tab>,
    mut print_opened: Signal<bool>,
) {
    if *crate::welcome::WELCOME_OPEN.peek() && crate::welcome::blocked_while_open(cmd) {
        return;
    }
    if crate::welcome::leaves_welcome(cmd) {
        crate::welcome::close_welcome();
    }
    match cmd {
        Cmd::New => {
            // A new label is edited on the Design screen. Leave any focused
            // field first (an in-place text edit applies on blur), then let the
            // file strip ask before unsaved edits are replaced.
            tab.set(Tab::Design);
            spawn(async move {
                crate::flush_active_field().await;
                crate::file_bar::request_new_label(editor, selected);
            });
        }
        Cmd::Save => {
            crate::file_bar::request_save(editor);
        }
        Cmd::Open => {
            crate::canvas::flush_text_edit();
            #[cfg(feature = "desktop")]
            spawn(crate::file_bar::open_with_dialog());
            #[cfg(kind_mobile)]
            spawn(crate::file_bar::open_with_native_picker());
            #[cfg(not(any(feature = "desktop", kind_mobile)))]
            crate::file_bar::open_web_picker();
        }
        Cmd::SaveTemplate => {
            crate::canvas::flush_text_edit();
            // A dialog, so it opens over any screen (Design, Templates or the
            // Welcome screen) and names the label being edited right now.
            crate::library::mine::open_save_template();
        }
        Cmd::BrowsePresets => {
            tab.set(Tab::Presets);
            *crate::library_panel::BROWSE_OPEN.write() = true;
        }
        // Undo and Redo from the system menu take Cmd+Z away from text fields:
        // while one has focus they are passed on to it.
        Cmd::Do(a @ (Action::Undo | Action::Redo)) => {
            spawn(async move {
                let js = "return (() => { const a = document.activeElement; return !!a && (a.tagName === 'INPUT' || a.tagName === 'TEXTAREA' || a.isContentEditable); })()";
                let editing = document::eval(js)
                    .await
                    .ok()
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                if editing {
                    let command = if a == Action::Undo { "undo" } else { "redo" };
                    let _ = document::eval(&format!("document.execCommand('{command}')"));
                } else if *DESIGN_OPEN.peek() {
                    actions::run(editor, selected, a);
                }
            });
        }
        Cmd::Do(a) => {
            actions::run(editor, selected, a);
        }
        Cmd::Insert(kind) => {
            let added = palette::add(&mut editor.write(), kind);
            if let Some(i) = added {
                selected.set(Some(i));
            }
        }
        Cmd::Zoom(z) => *ZOOM_CHOICE.write() = z,
        // The view options have one owner, `canvas::snap`, which also keeps
        // snap, grid and rulers between runs; Settings calls the same setters.
        Cmd::ToggleSnap => {
            let on = crate::canvas::snap::SNAP.peek().enabled;
            crate::canvas::snap::set_snap_enabled(!on);
        }
        Cmd::ToggleGrid => crate::canvas::snap::cycle_grid(),
        Cmd::ToggleGuides => {
            let on = crate::canvas::snap::SNAP.peek().guides;
            crate::canvas::snap::set_guides_shown(!on);
        }
        Cmd::ToggleRulers => {
            let on = crate::canvas::snap::SNAP.peek().rulers;
            crate::canvas::snap::set_rulers(!on);
        }
        Cmd::AddGuideH => {
            let size = editor.read().document().media.size;
            let mm = size.length.unwrap_or(size.width).0 as f64 / 2_000.0;
            crate::canvas::snap::GUIDES.write().add_horizontal(mm);
        }
        Cmd::AddGuideV => {
            let size = editor.read().document().media.size;
            crate::canvas::snap::GUIDES
                .write()
                .add_vertical(size.width.0 as f64 / 2_000.0);
        }
        Cmd::GoPresets => tab.set(Tab::Presets),
        Cmd::OpenLabelProperties => {
            tab.set(Tab::Design);
            crate::label_menu::open();
        }
        Cmd::ExpandAll => fold::expand_all(),
        Cmd::CollapseAll => fold::collapse_all(),
        Cmd::SetupPrinter => {
            // The menu opens the standalone setup with no pressed device; the
            // screen seeds a row from the restored printer choice.
            *crate::print_tab::SETUP_ENTRY.write() = None;
            *crate::SETUP_OPEN.write() = true;
        }
        Cmd::ManagePrinters => crate::printer_picker::manage_printers(),
        Cmd::OpenSettings => crate::settings::open_settings(),
        Cmd::GoPrint => {
            print_opened.set(true);
            tab.set(Tab::Print);
        }
        Cmd::PrintTest => {
            print_opened.set(true);
            tab.set(Tab::Print);
            *crate::print_tab::REQUEST_TEST.write() = true;
        }
        Cmd::FollowPrinter => editor
            .write()
            .set_dpi_choice(reyin_model::media::DpiChoice::UsePrinter),
        Cmd::EditVariables => {
            tab.set(Tab::Design);
            crate::shell::show_variables();
        }
        Cmd::ResetLayout => reset_layout(),
        Cmd::Rename => {
            tab.set(Tab::Design);
            crate::context_menu::begin_rename();
        }
        Cmd::Shortcuts => *HELP.write() = Some(HELP_SHORTCUTS),
        // About is a section of Settings; there is no second About dialog.
        Cmd::About => crate::settings::open_settings_at(crate::settings::Section::About),
        Cmd::Welcome => crate::welcome::open_welcome(),
        #[cfg(feature = "native-api")]
        Cmd::GoBatch => tab.set(Tab::Batch),
        #[cfg(feature = "native-api")]
        Cmd::GoAutomations => tab.set(Tab::Automations),
        // Opens the list of recent batches in the Batch workspace.
        #[cfg(feature = "native-api")]
        Cmd::RecentBatches => {
            tab.set(Tab::Batch);
            *crate::screens::state::RECENT_OPEN.write() = true;
            crate::screens::state::refresh_recent(true);
        }
    }
}

/// Reset the workspace layout: every group in the side panels expanded, the
/// rail back to its start, the side panels and Inspector collapsed (the same
/// outcome as Settings > Reset all settings for the panels, without changing the stored
/// default). View > Reset layout and Settings > General both call this.
pub(crate) fn reset_layout() {
    fold::reset();
    crate::shell::reset_rail();
    crate::close_panels();
    crate::shell::close_overlay();
}

/// The Help dialog (keyboard shortcuts; About reyin is the About section of
/// Settings). Mount it once from the dialog host; the shared Dialog gives
/// native focus containment and Escape.
#[component]
pub fn HelpDialog() -> Element {
    if HELP().is_none() {
        return rsx! {};
    }
    rsx! {
        crate::ui::dialog::Dialog {
            id: "help-dialog",
            title: "Keyboard shortcuts",
            on_close: move |_| *HELP.write() = None,
            table { class: "shortcut-table",
                for s in crate::actions::shortcuts::listed() {
                    tr { key: "{s.keys}",
                        th { "{s.keys}" }
                        td { "{s.what}" }
                    }
                }
            }
            p { class: "field-hint", "Shortcuts work anywhere in Design except while you type in a text box. Right-click an element or a layer for the same actions." }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx(design: bool, sel: bool) -> Ctx {
        Ctx {
            design,
            has_selection: sel,
            can_paste: false,
            can_modify: sel,
            at_top: false,
            at_bottom: false,
            locked: false,
            recent: false,
        }
    }

    fn ctx_locked() -> Ctx {
        Ctx {
            design: true,
            has_selection: true,
            can_paste: false,
            can_modify: false,
            at_top: false,
            at_bottom: false,
            locked: true,
            recent: false,
        }
    }

    #[test]
    fn a_locked_selection_disables_edits_but_keeps_unlock_and_copy() {
        assert!(enabled(Cmd::Do(Action::ToggleLock), ctx_locked()));
        assert!(enabled(Cmd::Do(Action::Copy), ctx_locked()));
        for locked_out in [
            Action::Cut,
            Action::Duplicate,
            Action::Delete,
            Action::ToggleHide,
            Action::Move(LayerMove::Forward),
            Action::Move(LayerMove::ToBack),
        ] {
            assert!(
                !enabled(Cmd::Do(locked_out), ctx_locked()),
                "{locked_out:?} must be disabled on a locked layer"
            );
        }
        assert!(!enabled(Cmd::Rename, ctx_locked()));
        // Unlocked: the same rows are enabled again.
        assert!(enabled(Cmd::Do(Action::Delete), ctx(true, true)));
        assert!(enabled(Cmd::Rename, ctx(true, true)));
    }

    #[test]
    fn the_bar_has_the_expected_menus_with_unique_entries() {
        let m = menus();
        let titles: Vec<_> = m.iter().map(|m| m.title).collect();
        assert_eq!(
            titles,
            [
                "File",
                "Edit",
                "Insert",
                "Arrange",
                "View",
                "Printers",
                variables_menu_title(),
                "Help"
            ]
        );
        for menu in &m {
            let labels: Vec<_> = menu
                .items
                .iter()
                .filter_map(|i| match i {
                    Item::Entry { label, .. } => Some(*label),
                    Item::Sep => None,
                })
                .collect();
            assert!(!labels.is_empty(), "{}", menu.title);
            let mut sorted = labels.clone();
            sorted.sort_unstable();
            sorted.dedup();
            assert_eq!(sorted.len(), labels.len(), "{} repeats a label", menu.title);
        }
    }

    #[test]
    fn file_new_is_in_the_file_menu_with_the_platform_shortcut() {
        let file = menus()
            .into_iter()
            .find(|m| m.title == "File")
            .expect("File");
        let new = file.items.iter().find_map(|item| match item {
            Item::Entry { label, cmd, .. } if *cmd == Cmd::New => Some(*label),
            _ => None,
        });
        assert_eq!(
            new,
            Some("New label"),
            "File > New label exists in every build"
        );
        assert_eq!(accelerator(Cmd::New), Some("CmdOrCtrl+N"));
        // Cmd/Ctrl+N is New now, not the Templates page.
        assert_eq!(accelerator(Cmd::GoPresets), None);
        // The desktop system menu uses the accelerator; the web menu is the entry.
        if cfg!(feature = "desktop") {
            assert!(accelerator(Cmd::New).is_some());
        } else {
            assert_eq!(
                crate::actions::shortcuts::app_command("n", true),
                None,
                "the browser owns Cmd/Ctrl+N; the web File menu carries New"
            );
        }
    }

    #[test]
    fn file_save_as_template_opens_the_one_save_dialog() {
        // The File menu is where a person looks for it, and it is the same one
        // dialog the Templates surface opens.
        let file = menus()
            .into_iter()
            .find(|m| m.title == "File")
            .expect("File");
        let entry = file.items.iter().find_map(|item| match item {
            Item::Entry { label, cmd, .. } if *cmd == Cmd::SaveTemplate => Some(*label),
            _ => None,
        });
        assert_eq!(entry, Some("Save as template…"));
        assert!(
            enabled(Cmd::SaveTemplate, ctx(false, false)),
            "works on any screen"
        );
        fn app() -> Element {
            let editor = use_signal(|| Editor::new(crate::test_label_document(50_000, 30_000)));
            let selected = use_signal(|| None::<usize>);
            let tab = use_signal(|| Tab::Presets);
            let print_opened = use_signal(|| false);
            use_hook(move || {
                *crate::library::mine::SAVE_TEMPLATE_OPEN.write() = false;
                crate::welcome::close_welcome();
                run_cmd(Cmd::SaveTemplate, editor, selected, tab, print_opened);
                assert!(crate::library::mine::SAVE_TEMPLATE_OPEN());
                assert_eq!(tab(), Tab::Presets, "the screen does not change");
                *crate::library::mine::SAVE_TEMPLATE_OPEN.write() = false;
            });
            rsx! { span { "save as template" } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }

    #[test]
    fn about_opens_the_about_section_of_settings_and_no_second_dialog() {
        fn app() -> Element {
            let editor = use_signal(|| Editor::new(crate::test_label_document(50_000, 30_000)));
            let selected = use_signal(|| None::<usize>);
            let tab = use_signal(|| Tab::Design);
            let print_opened = use_signal(|| false);
            use_hook(move || {
                run_cmd(Cmd::About, editor, selected, tab, print_opened);
                assert!(crate::settings::SETTINGS_OPEN());
                assert_eq!(
                    crate::settings::SETTINGS_SECTION(),
                    crate::settings::Section::About
                );
                assert!(HELP().is_none(), "Help shows the shortcuts only");
            });
            rsx! {
                HelpDialog {}
                crate::settings::SettingsDialog { editor }
            }
        }
        let mut dom = VirtualDom::new(app);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(!html.contains("help-dialog"), "{html}");
        assert!(html.contains(">About</h3>"), "{html}");
        assert!(html.contains(env!("CARGO_PKG_VERSION")), "{html}");
    }

    #[test]
    fn reset_layout_collapses_the_panels_like_settings_reset() {
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        fn app() -> Element {
            let editor = use_signal(|| Editor::new(crate::test_label_document(50_000, 30_000)));
            let selected = use_signal(|| None::<usize>);
            let tab = use_signal(|| Tab::Design);
            let print_opened = use_signal(|| false);
            use_hook(move || {
                crate::open_panels();
                crate::fold::set_open("insp-text", false);
                assert!(crate::panels_open());
                run_cmd(Cmd::ResetLayout, editor, selected, tab, print_opened);
                assert!(!crate::panels_open(), "the panel stack collapses");
                assert!(
                    !crate::shell::ELEMENT_OPEN(),
                    "Element Properties collapses"
                );
                assert!(!crate::shell::LAYERS_OPEN());
                assert!(!crate::shell::RAIL_OPEN());
                assert!(
                    crate::fold::is_open("insp-text"),
                    "Reset layout expands the sections"
                );
            });
            rsx! { span { "reset" } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }

    #[test]
    fn rename_survives_the_panel_mount_when_panels_start_collapsed() {
        fn app() -> Element {
            let editor = use_signal(|| Editor::new(crate::test_label_document(50_000, 30_000)));
            let selected = use_signal(|| Some(0usize));
            let tab = use_signal(|| Tab::Design);
            let print_opened = use_signal(|| false);
            use_hook(move || {
                crate::close_panels();
                crate::welcome::close_welcome();
                run_cmd(Cmd::Rename, editor, selected, tab, print_opened);
                assert!(crate::panels_open(), "Rename shows the panel stack");
            });
            rsx! { crate::layers_panel::LayersPanel { editor, selected } }
        }
        let mut dom = VirtualDom::new(app);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(
            html.contains("aria-label=\"Layer name\""),
            "the rename box is still open after the card mounts: {html}"
        );
        assert!(html.contains("Save name"));
    }

    #[test]
    fn file_new_creates_a_new_document_and_guards_unsaved_edits() {
        fn clean() -> Element {
            let editor = use_signal(|| {
                let ed = Editor::new(crate::test_label_document(50_000, 30_000));
                crate::file_bar::mark_saved(&ed);
                ed
            });
            let selected = use_signal(|| None::<usize>);
            let tab = use_signal(|| Tab::Presets);
            let print_opened = use_signal(|| false);
            use_hook(move || {
                crate::welcome::close_welcome();
                run_cmd(Cmd::New, editor, selected, tab, print_opened);
                assert_eq!(tab(), Tab::Design, "a new label opens Design");
                assert_eq!(editor.read().document().name, "Untitled label");
                assert!(editor.read().document().elements.is_empty());
                assert!(!crate::file_bar::NEW_PENDING());
            });
            rsx! { span { "clean" } }
        }
        fn unsaved() -> Element {
            let editor = use_signal(|| {
                let mut ed = Editor::new(crate::test_label_document(50_000, 30_000));
                crate::file_bar::mark_saved(&ed);
                ed.set_name("Work in progress");
                ed
            });
            let selected = use_signal(|| None::<usize>);
            let tab = use_signal(|| Tab::Design);
            let print_opened = use_signal(|| false);
            use_hook(move || {
                run_cmd(Cmd::New, editor, selected, tab, print_opened);
                assert!(
                    crate::file_bar::NEW_PENDING(),
                    "unsaved edits ask before they are replaced"
                );
                assert_eq!(
                    editor.read().document().name,
                    "Work in progress",
                    "nothing is lost before the answer"
                );
            });
            rsx! { span { "unsaved" } }
        }
        for app in [clean, unsaved] {
            let mut dom = VirtualDom::new(app);
            assert!(!dom.rebuild_to_vec().edits.is_empty());
            let mut reset = VirtualDom::new(|| {
                *crate::file_bar::NEW_PENDING.write() = false;
                rsx! { span { "reset" } }
            });
            reset.rebuild_to_vec();
        }
    }

    #[test]
    fn insert_offers_every_palette_kind() {
        let m = menus();
        let insert = m.iter().find(|m| m.title == "Insert").expect("insert");
        for (kind, _, _) in palette::KINDS {
            assert!(
                insert
                    .items
                    .iter()
                    .any(|i| matches!(i, Item::Entry { cmd: Cmd::Insert(k), .. } if *k == kind)),
                "{kind:?}"
            );
        }
    }

    #[test]
    fn no_menu_item_is_a_placeholder() {
        for menu in menus() {
            for item in &menu.items {
                if let Item::Entry { label, .. } = item {
                    let l = label.to_lowercase();
                    assert!(
                        !l.contains("coming") && !l.contains("not built") && !l.contains("soon"),
                        "{label} looks like a placeholder"
                    );
                }
            }
        }
    }

    #[test]
    fn settings_have_one_entry_and_no_scale_list() {
        let m = menus();
        assert!(m.iter().all(|menu| menu.title != "Settings"));
        let mut settings = 0;
        for menu in &m {
            for item in &menu.items {
                if let Item::Entry { label, cmd, .. } = item {
                    if *cmd == Cmd::OpenSettings {
                        settings += 1;
                    }
                    assert!(
                        !label.contains("Interface scale"),
                        "{label}: scale lives only in the Settings dialog"
                    );
                }
            }
        }
        assert_eq!(settings, 1, "exactly one way into Settings");
        let view = m.iter().find(|m| m.title == "View").expect("view");
        assert!(view.items.iter().any(|i| matches!(
            i,
            Item::Entry {
                cmd: Cmd::ResetLayout,
                ..
            }
        )));
    }

    #[test]
    fn every_item_can_be_enabled_and_explains_when_it_cannot() {
        // run_cmd is an exhaustive match, so every Cmd has an arm (the compiler checks
        // that); this proves no row is permanently dead and that greyed rows explain.
        let mut with_clipboard = ctx(true, true);
        with_clipboard.can_paste = true;
        let contexts = [
            with_clipboard,
            ctx(true, true),
            ctx(true, false),
            ctx(false, false),
        ];
        for menu in menus() {
            for item in &menu.items {
                if let Item::Entry { label, cmd, .. } = item {
                    let reachable = contexts.iter().any(|c| enabled(*cmd, *c));
                    assert!(reachable, "{label} is never enabled");
                    for c in contexts {
                        assert_eq!(
                            disabled_reason(*cmd, c).is_empty(),
                            enabled(*cmd, c),
                            "{label}: a disabled item says how to enable it, an enabled one does not"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn toggles_show_check_marks() {
        let on = Checks {
            snap: true,
            grid: false,
            guides: true,
            rulers: false,
            zoom: 100,
        };
        assert!(checked(Cmd::ToggleSnap, on));
        assert!(!checked(Cmd::ToggleGrid, on));
        assert!(checked(Cmd::ToggleGuides, on));
        assert!(!checked(Cmd::ToggleRulers, on));
        assert!(checked(Cmd::Zoom(100), on));
        assert!(!checked(Cmd::Zoom(50), on));
        let view = menus()
            .into_iter()
            .find(|m| m.title == "View")
            .expect("view");
        let (rows, _) = menu_rows(&view, ctx(true, false), on);
        let ticked = rows
            .iter()
            .filter(|r| matches!(r, MenuRow::Entry(e) if e.checked))
            .count();
        assert_eq!(ticked, 3, "snap, guides and the 100% zoom");
    }

    #[test]
    fn disabled_items_explain_how_to_enable_them() {
        assert_eq!(
            disabled_reason(Cmd::Do(Action::Delete), ctx(true, false)),
            "Select an element on the label first."
        );
        assert_eq!(
            disabled_reason(Cmd::Insert(Kind::Text), ctx(false, false)),
            "Open the Design tab to use this."
        );
        assert_eq!(
            disabled_reason(Cmd::Do(Action::Paste), ctx(true, true)),
            "Copy or cut an element first."
        );
        assert!(disabled_reason(Cmd::Do(Action::Delete), ctx_locked()).contains("locked"));
    }

    #[test]
    fn items_grey_out_when_they_cannot_run() {
        // Print screen: editing items are off, navigation stays on (Undo and Redo stay
        // on so text fields there keep Cmd+Z).
        assert!(enabled(Cmd::Do(Action::Undo), ctx(false, false)));
        assert!(!enabled(Cmd::Do(Action::Delete), ctx(false, true)));
        assert!(!enabled(Cmd::Insert(Kind::Text), ctx(false, false)));
        assert!(enabled(Cmd::GoPrint, ctx(false, false)));
        assert!(enabled(Cmd::OpenSettings, ctx(false, false)));
        // Design screen: selection-only items need a selection; paste needs the clipboard.
        assert!(!enabled(Cmd::Do(Action::Delete), ctx(true, false)));
        assert!(enabled(Cmd::Do(Action::Delete), ctx(true, true)));
        assert!(!enabled(Cmd::Do(Action::Paste), ctx(true, true)));
        let mut c = ctx(true, true);
        c.can_paste = true;
        assert!(enabled(Cmd::Do(Action::Paste), c));
        c.at_top = true;
        assert!(!enabled(Cmd::Do(Action::Move(LayerMove::ToFront)), c));
        assert!(enabled(Cmd::Do(Action::Move(LayerMove::ToBack)), c));
    }

    #[test]
    fn duplicate_uses_all_selected_layers_to_determine_if_it_is_available() {
        let mut c = ctx(true, true);
        c.locked = true;
        c.can_modify = false;
        assert!(!enabled(Cmd::Do(Action::Duplicate), c));
        c.can_modify = true;
        assert!(enabled(Cmd::Do(Action::Duplicate), c));
    }

    #[test]
    fn the_browser_file_picker_target_exists() {
        let file_bar = include_str!("file_bar.rs");
        assert!(file_bar.contains("id: \"file-open-input\""));
    }

    #[test]
    fn every_menu_row_dispatches_its_own_command() {
        let ctx = ctx(true, true);
        for menu in menus() {
            let (rows, cmds) = menu_rows(&menu, ctx, Checks::default());
            assert_eq!(rows.len(), cmds.len(), "{}", menu.title);
            assert_eq!(rows.len(), menu.items.len(), "{}", menu.title);
            for (row, expected) in menu.items.iter().zip(rows.iter().zip(cmds.iter())) {
                let (drawn, command) = expected;
                match row {
                    Item::Sep => {
                        assert!(matches!(drawn, MenuRow::Separator), "{}", menu.title);
                        assert_eq!(*command, None, "a separator runs nothing: {}", menu.title);
                    }
                    Item::Entry { label, cmd, .. } => {
                        assert!(
                            matches!(drawn, MenuRow::Entry(entry) if entry.label == *label),
                            "{}: row text matches the menu entry",
                            menu.title
                        );
                        assert_eq!(*command, Some(*cmd), "{}: {label}", menu.title);
                    }
                }
            }
        }
    }

    #[test]
    fn a_locked_selection_disables_cut_and_delete() {
        let locked = Ctx {
            design: true,
            has_selection: true,
            can_paste: false,
            can_modify: false,
            at_top: false,
            at_bottom: false,
            locked: true,
            recent: false,
        };
        assert!(!enabled(Cmd::Do(Action::Cut), locked));
        assert!(!enabled(Cmd::Do(Action::Delete), locked));
        let unlocked = Ctx {
            can_modify: true,
            locked: false,
            ..locked
        };
        assert!(enabled(Cmd::Do(Action::Cut), unlocked));
        assert!(enabled(Cmd::Do(Action::Delete), unlocked));
        // View toggles are available on Design regardless of selection.
        assert!(enabled(Cmd::ToggleSnap, locked));
        assert!(enabled(Cmd::ToggleRulers, locked));
    }

    #[test]
    fn the_printers_menu_offers_standalone_setup() {
        let menus = menus();
        let printers = menus
            .iter()
            .find(|menu| menu.title == "Printers")
            .expect("printers menu");
        assert!(printers.items.iter().any(|item| {
            matches!(
                item,
                Item::Entry {
                    cmd: Cmd::SetupPrinter,
                    ..
                }
            )
        }));
        assert!(enabled(Cmd::SetupPrinter, ctx(true, false)));
        assert!(
            printers.items.iter().any(|item| {
                matches!(
                    item,
                    Item::Entry {
                        label: "Manage printers…",
                        cmd: Cmd::ManagePrinters,
                        ..
                    }
                )
            }),
            "the Printers menu offers Manage printers…"
        );
        assert!(enabled(Cmd::ManagePrinters, ctx(false, false)));
        assert!(
            printers.items.iter().any(|item| {
                matches!(
                    item,
                    Item::Entry {
                        cmd: Cmd::PrintTest,
                        ..
                    }
                )
            }),
            "the Printers menu offers Print a test label"
        );
        assert!(enabled(Cmd::PrintTest, ctx(false, false)));
    }

    /// Printers > Manage printers… is a deep link: Settings opens on Printers.
    #[test]
    fn manage_printers_opens_settings_on_the_printers_section() {
        fn app() -> Element {
            let editor = use_signal(|| Editor::new(crate::test_label_document(40_000, 30_000)));
            let selected = use_signal(|| None::<usize>);
            let tab = use_signal(|| Tab::Design);
            let print_opened = use_signal(|| false);
            use_hook(move || {
                crate::welcome::close_welcome();
                assert!(!*crate::settings::SETTINGS_OPEN.peek());
                run_cmd(Cmd::ManagePrinters, editor, selected, tab, print_opened);
                assert!(*crate::settings::SETTINGS_OPEN.peek());
                assert_eq!(
                    *crate::settings::SETTINGS_SECTION.peek(),
                    crate::settings::Section::Printers
                );
                assert_eq!(tab(), Tab::Design, "the screen behind does not change");
            });
            rsx! { span { "manage" } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }

    #[test]
    fn the_bar_and_dialog_mount() {
        fn app() -> Element {
            let editor = use_signal(|| Editor::new(crate::test_label_document(40_000, 30_000)));
            let selected = use_signal(|| None::<usize>);
            let tab = use_signal(|| Tab::Design);
            let print_opened = use_signal(|| false);
            rsx! {
                MenuBar { editor, selected, tab, print_opened }
                HelpDialog {}
            }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }

    /// Every (title, label, command) of a menu list, flattened.
    #[cfg(feature = "native-api")]
    fn flat(menus: &[Menu]) -> Vec<(&'static str, &'static str, Cmd)> {
        menus
            .iter()
            .flat_map(|m| {
                m.items.iter().filter_map(|i| match i {
                    Item::Entry { label, cmd, .. } => Some((m.title, *label, *cmd)),
                    Item::Sep => None,
                })
            })
            .collect()
    }

    #[cfg(feature = "native-api")]
    #[test]
    fn the_native_menus_carry_every_batch_and_automation_entry() {
        use reyin_editor_core::screens::{Availability, Capabilities};
        let ready = Capabilities {
            batch: Availability::Ready,
            automation: Availability::Ready,
        };
        let shown = flat(&menus_for(&ready));
        for (title, label, cmd) in [
            ("File", "Batch print from data\u{2026}", Cmd::GoBatch),
            ("File", "Recent batches", Cmd::RecentBatches),
            ("Printers", "Print from a data file\u{2026}", Cmd::GoBatch),
            ("Automations", "Flows and runs\u{2026}", Cmd::GoAutomations),
        ] {
            assert!(
                shown.contains(&(title, label, cmd)),
                "{title} > {label} missing"
            );
        }
        // File: after "Browse templates", before Print.
        let file: Vec<_> = shown
            .iter()
            .filter(|(t, ..)| *t == "File")
            .map(|(_, l, _)| *l)
            .collect();
        let at = |name: &str| file.iter().position(|l| *l == name).expect(name);
        assert!(at("Browse templates") < at("Batch print from data\u{2026}"));
        assert!(at("Recent batches") < at("Print\u{2026}"));
        // While checking the structure is the same (the system menu is built once).
        assert_eq!(flat(&menus_for(&Capabilities::desktop_checking())), shown);
        // The web capabilities give exactly the web menus; a build without automation has no
        // automation entry; the recent list is greyed with its reason.
        assert_eq!(flat(&menus_for(&Capabilities::web())), flat(&menus()));
        let batch_only = Capabilities {
            batch: Availability::Ready,
            automation: Availability::NotInThisBuild,
        };
        assert!(
            !flat(&menus_for(&batch_only))
                .iter()
                .any(|(_, _, c)| *c == Cmd::GoAutomations)
        );
        let c = ctx(true, false);
        assert!(!enabled(Cmd::RecentBatches, c));
        assert_eq!(
            disabled_reason(Cmd::RecentBatches, c),
            "Batch printing is not ready yet."
        );
        // Whenever the Batch workspace is ready the entry is on, also with nothing listed yet: the
        // list reads the journal when it opens, so a batch a restart left unfinished is found.
        let ready = Ctx { recent: true, ..c };
        assert!(enabled(Cmd::RecentBatches, ready));
        assert_eq!(disabled_reason(Cmd::RecentBatches, ready), "");
        assert!(enabled(Cmd::GoBatch, c) && enabled(Cmd::GoAutomations, c));
    }

    /// The menu that holds Edit variables, Insert a counter and Insert a date is called
    /// "Label data" in the browser, where "Automations" would name counters and dates.
    #[test]
    fn the_variables_menu_is_named_for_what_it_holds() {
        assert_eq!(
            variables_menu_title(),
            if cfg!(feature = "native-api") {
                "Automations"
            } else {
                "Label data"
            }
        );
        let m = menus();
        let menu = m
            .iter()
            .find(|menu| menu.title == variables_menu_title())
            .expect("the menu");
        let labels: Vec<_> = menu
            .items
            .iter()
            .filter_map(|i| match i {
                Item::Entry { label, .. } => Some(*label),
                Item::Sep => None,
            })
            .collect();
        assert_eq!(
            labels,
            [
                "Edit variables\u{2026}",
                "Insert a counter",
                "Insert a date"
            ]
        );
        if !cfg!(feature = "native-api") {
            assert!(m.iter().all(|menu| menu.title != "Automations"));
        }
    }
}
