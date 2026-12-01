//! Acceptance of the batch and automation screens: the table of keyboard paths (an
//! integration test, because it reads the source of the screens, which screen code must never do). One row
//! per screen and action of the UI plan, naming the existing test that proves Tab, Enter, Esc and the
//! arrows for it. A row whose test does not exist fails, and so does a screen of the plan without a
//! row, so a package that adds a screen adds its row or the gate says so.

use std::path::{Path, PathBuf};

/// `(screen, action, file under src/screens, test)`.
const KEYBOARD_PATHS: &[(&str, &str, &str, &str)] = &[
    (
        "batch data",
        "Escape cancels a read",
        "batch/tests.rs",
        "escape_cancels_reading",
    ),
    (
        "batch data",
        "Tab reaches every action; each is a real button",
        "batch/tests.rs",
        "tab_order_follows_the_page_and_every_action_is_a_real_button",
    ),
    (
        "batch template",
        "arrows and Enter on the template list",
        "batch/tests.rs",
        "arrows_and_enter_on_the_match_list",
    ),
    (
        "batch map",
        "arrows, Enter and Escape in the column picker",
        "batch/map_step/tests.rs",
        "arrows_enter_and_escape_in_the_column_picker",
    ),
    (
        "batch map",
        "Enter saves a mapping and never replaces by itself",
        "batch/map_step/tests.rs",
        "enter_saves_with_the_name_field_focused_and_never_replaces_by_itself",
    ),
    (
        "batch preview",
        "arrows and Enter in the preview row listbox",
        "batch/preview_step/tests.rs",
        "arrows_and_enter_in_the_row_list",
    ),
    (
        "batch preview",
        "arrows move between the row filters",
        "batch/preview_step/tests.rs",
        "filter_keys_move_between_the_filters",
    ),
    (
        "batch preview",
        "Escape cancels a running plan",
        "batch/preview_step/tests.rs",
        "escape_cancels_a_running_plan",
    ),
    (
        "batch run",
        "Print, Pause, Stop and Retry are buttons in tab order (the dialog is a native window)",
        "batch/run_step/tests.rs",
        "print_pause_stop_and_retry_are_buttons_in_tab_order",
    ),
    (
        "batch run",
        "arrows move through the results and the filters",
        "batch/run_step/tests.rs",
        "arrows_move_through_the_results_and_the_filters",
    ),
    (
        "recent batches",
        "one named native button per batch, in list order",
        "batch/run_step/tests.rs",
        "recent_actions_are_native_buttons_in_tab_order_with_names",
    ),
    (
        "automation tabs and flow list",
        "Enter and Space press the switch of a flow",
        "automation/tests.rs",
        "enter_and_space_press_the_switch",
    ),
    (
        "automation tabs and flow list",
        "arrows in the list do not toggle",
        "automation/tests.rs",
        "arrows_in_the_list_do_not_toggle_and_do_not_panic_without_focus_handles",
    ),
    (
        "automation tabs and flow list",
        "Escape closes the delete dialog",
        "automation/tests.rs",
        "escape_closes_the_delete_dialog",
    ),
    (
        "flow builder",
        "Enter and Space add a step once",
        "automation/builder/tests.rs",
        "enter_and_space_add_a_step_once",
    ),
    (
        "flow builder",
        "arrows move between the checks",
        "automation/builder/tests.rs",
        "arrows_in_the_checks_move_between_them",
    ),
    (
        "flow builder",
        "Escape closes the picker",
        "automation/builder/tests.rs",
        "escape_closes_the_picker_and_a_choice_picks",
    ),
    (
        "connections",
        "Enter and Space open a row",
        "automation/connections/tests.rs",
        "enter_and_space_open_a_row",
    ),
    (
        "connections",
        "Escape returns to the list",
        "automation/connections/tests.rs",
        "escape_returns_to_the_list",
    ),
    (
        "inbound endpoints",
        "Enter and Space open a row",
        "automation/inbound/tests.rs",
        "enter_and_space_open_a_row",
    ),
    (
        "inbound endpoints",
        "Escape returns to the list",
        "automation/inbound/tests.rs",
        "escape_returns_to_the_list",
    ),
    (
        "run history",
        "Enter and Space choose a flow and open a run",
        "automation/history/tests.rs",
        "enter_and_space_choose_a_flow_and_open_a_run",
    ),
    (
        "run history",
        "Escape closes the dry run and the open run",
        "automation/history/tests.rs",
        "escape_closes_the_dry_run_panel_and_the_open_run",
    ),
    (
        "confirmation inbox",
        "Print, Try again and Stop are named native buttons in page order",
        "automation/inbox/tests.rs",
        "the_inbox_actions_are_native_buttons_in_tab_order_with_names",
    ),
    (
        "import wizard",
        "Escape leaves, a choice is a pick",
        "automation/import/tests.rs",
        "escape_leaves_unless_a_call_is_running_and_a_choice_is_a_pick",
    ),
    (
        "import wizard",
        "every action, Approve last, is a named native button",
        "automation/import/tests.rs",
        "the_wizard_actions_are_native_buttons_in_tab_order_with_names",
    ),
    (
        "pack flow",
        "arrows, Enter and Escape in the pack and job lists",
        "pack/tests.rs",
        "arrows_enter_and_escape_in_the_pack_and_group_lists",
    ),
    (
        "pack flow",
        "Escape wipes the key box; Tab leaves it; the key box has no copy path",
        "pack/tests.rs",
        "prompt_field_no_copy_no_history",
    ),
    (
        "pack flow",
        "Enter in a field of the entry form checks the labels, only when it is complete",
        "pack/tests.rs",
        "enter_checks_the_labels_only_when_every_field_is_filled_and_clear",
    ),
    (
        "pack flow",
        "Tab follows the reading order and every action is a real button",
        "pack/tests.rs",
        "tab_order_is_the_reading_order",
    ),
    (
        "pack library",
        "Escape closes the editor and the import review",
        "pack/tests.rs",
        "escape_closes_the_editor_and_the_import_review",
    ),
    (
        "pack library",
        "Tab follows the reading order; every action of the editor, the review and the save panel is a named button",
        "pack/tests.rs",
        "the_editor_and_the_review_are_real_buttons_in_reading_order",
    ),
    (
        "pack library",
        "Edit, Export and Delete of a row are named buttons; a built-in row has Export only",
        "pack/tests.rs",
        "builtin_rows_offer_export_and_duplicate_only",
    ),
    (
        "pack flow",
        "Continue and Stop of a recovered run are named buttons (the confirmation is a native window)",
        "pack/tests.rs",
        "a_recovered_run_offers_continue_and_stop_and_an_interrupted_one_only_stop",
    ),
    (
        "print queue drawer: batches and packs",
        "move, open and remove are named buttons; the edges cannot move",
        "queue/tests.rs",
        "every_action_is_a_named_button_and_the_edges_cannot_move",
    ),
    (
        "print queue drawer: batches and packs",
        "arrows and Enter in the list; Escape belongs to the dialog",
        "queue/tests.rs",
        "arrows_and_enter_in_the_queue_list",
    ),
    (
        "print queue drawer: batches and packs",
        "Tab follows the reading order and every action is a real button",
        "queue/tests.rs",
        "tab_order_is_the_reading_order",
    ),
];

/// The screen modules under `src/screens/{batch,automation,pack}/` and the screen of this table each
/// belongs to. The set of modules is read from the folders (`modules_on_disk`) and must equal this
/// table's keys, so a package that adds a screen module (1412 to 1414: pack, queue) fails here until
/// it adds its module and its row.
const MODULE_SCREENS: &[(&str, &str)] = &[
    ("batch/data_step", "batch data"),
    ("batch/template_step", "batch template"),
    ("batch/map_step", "batch map"),
    ("batch/preview_step", "batch preview"),
    ("batch/run_step", "batch run"),
    ("batch/recent", "recent batches"),
    ("automation/hub", "automation tabs and flow list"),
    ("automation/tabs", "automation tabs and flow list"),
    ("automation/builder", "flow builder"),
    ("automation/connections", "connections"),
    ("automation/inbound", "inbound endpoints"),
    ("automation/history", "run history"),
    ("automation/inbox", "confirmation inbox"),
    ("automation/answer", "confirmation inbox"),
    ("automation/import", "import wizard"),
    ("pack/workspace", "pack flow"),
    ("queue/workspace", "print queue drawer: batches and packs"),
    ("pack/prompt", "pack flow"),
    ("pack/entry", "pack flow"),
    ("pack/editor", "pack library"),
    ("pack/import_review", "pack library"),
    ("pack/library", "pack library"),
];

/// Files that are not screens of their own (the stepper and the module files).
const NOT_SCREEN_MODULES: &[&str] = &["mod", "tests", "stepper", "state", "status"];

fn screens_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src/screens")
}

/// Whether `source` holds a `#[test] fn name(` (the attribute directly above the function).
fn has_test(source: &str, name: &str) -> bool {
    let needle = format!("fn {name}(");
    source.match_indices(&needle).any(|(at, _)| {
        source[..at]
            .trim_end()
            .rsplit('\n')
            .next()
            .is_some_and(|line| line.trim() == "#[test]")
    })
}

/// The screen modules found under `src/screens/{batch,automation}/`: a folder, or a `.rs` file whose
/// stem has no folder of the same name, as `area/name`.
fn modules_on_disk() -> Vec<String> {
    let mut found = Vec::new();
    for area in ["batch", "automation", "pack", "queue"] {
        let dir = screens_dir().join(area);
        for entry in std::fs::read_dir(&dir).expect("a screens folder").flatten() {
            let path = entry.path();
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or_default()
                .to_owned();
            if NOT_SCREEN_MODULES.contains(&stem.as_str()) {
                continue;
            }
            let name = format!("{area}/{stem}");
            if !found.contains(&name) {
                found.push(name);
            }
        }
    }
    found.sort();
    found
}

#[test]
fn every_screen_module_has_a_row() {
    let on_disk = modules_on_disk();
    for module in &on_disk {
        assert!(
            MODULE_SCREENS.iter().any(|(m, _)| m == module),
            "the screen module {module} has no entry in MODULE_SCREENS: add it with its keyboard row"
        );
    }
    for (module, screen) in MODULE_SCREENS {
        assert!(
            on_disk.iter().any(|m| m == module),
            "MODULE_SCREENS names {module}, which is not on disk"
        );
        assert!(
            KEYBOARD_PATHS.iter().any(|(s, ..)| s == screen),
            "{module}: the screen {screen:?} has no row in KEYBOARD_PATHS"
        );
    }
}

#[test]
fn every_row_names_a_real_test() {
    let screens: Vec<&str> = MODULE_SCREENS.iter().map(|(_, s)| *s).collect();
    for screen in &screens {
        assert!(
            KEYBOARD_PATHS.iter().any(|(s, ..)| s == screen),
            "the screen {screen:?} has no row in KEYBOARD_PATHS"
        );
    }
    for (screen, action, file, test) in KEYBOARD_PATHS {
        assert!(
            screens.contains(screen),
            "{screen:?} is not a screen of MODULE_SCREENS"
        );
        let source = std::fs::read_to_string(screens_dir().join(file))
            .unwrap_or_else(|e| panic!("{screen} / {action}: {file}: {e}"));
        assert!(
            has_test(&source, test),
            "{screen} / {action}: no #[test] fn {test} in {file}"
        );
    }
}

#[test]
fn the_table_scan_sees_a_missing_or_renamed_test() {
    let source = "#[test]\nfn a_real_one() {}\n\nfn not_a_test() {}\n";
    assert!(has_test(source, "a_real_one"));
    assert!(!has_test(source, "not_a_test"));
    assert!(!has_test(source, "gone"));
}

#[test]
fn the_pack_flow_and_the_drawer_have_their_paths_for_list_dialog_and_key_box() {
    // The pack list, the group list, the key box, the drawer list and its actions, the
    // recovered-run actions. The dialogs are native windows of the operating system (they take
    // Tab, Enter and Escape themselves; the host tests answer them), so no page row exists for them.
    let rows_of = |screen: &str| KEYBOARD_PATHS.iter().filter(|(s, ..)| *s == screen).count();
    assert_eq!(
        rows_of("pack flow"),
        5,
        "a row was added or deleted: update the count"
    );
    assert_eq!(
        rows_of("pack library"),
        3,
        "a row was added or deleted: update the count"
    );
    assert_eq!(
        rows_of("print queue drawer: batches and packs"),
        3,
        "a row was added or deleted: update the count"
    );
}
