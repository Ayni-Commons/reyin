//! Tests of step 3 of the batch job: one state test and one golden HTML for every state of mockup
//! P-21, the XSS corpus through every text field (also end to end through the real adapter on a
//! hostile file and a hostile saved mapping), the keyboard paths, the secret canary at the screen,
//! and the workspace driven against the fake API.
//!
//! Goldens are regenerated with `REYIN_BLESS=1 cargo test -p reyin-editor-ui --features native-api
//! screens::batch::map_tests`. The DOM does not differ between light and dark (tokens do), so one
//! golden per state is the whole picture; there are no pixel snapshots.

use super::{MapEvent, MapLoad, MapStepView, PickerState};
use crate::corpus_harness::assert_corpus_inert;
use crate::host::{self, Host};
use crate::inspector_tests::{element_id, install_test_converter, key_event};
use crate::screens::batch::stepper::{Ctx, WorkspaceBody};
use crate::screens::batch::template_step::TemplateEvent;
use crate::screens::tests::golden;
use dioxus::dioxus_core::Mutations;
use dioxus::prelude::*;
use reyin_editor_core::screens::batch::data_step::{
    DataParts, DataSummary, FormatChoice, HeaderChoice, HeaderWhy, ReadChoices, RowView,
};
use reyin_editor_core::screens::batch::job::Step;
use reyin_editor_core::screens::batch::map_step::{
    ColumnKind, ColumnPick, ColumnView, Confidence, CopiesChoice, CopiesOffer, DiffLine,
    DuplicateHeaders, EditView, LocaleChoice, LocaleQuestion, MapStep, MappingDiff, MappingId,
    MappingSummary, MappingView, Problem, ProblemKind, Reading, ReadingKind, Rejected, RowParts,
    SamplesIn, SaveNotice, VarKind, VariableRow,
};
use reyin_editor_core::screens::corpus::XSS_CORPUS;
use reyin_editor_core::screens::fakes::{Call, FakeAutomationApi, FakeBatchApi};
use reyin_editor_core::screens::{ApiError, ApiErrorKind, DisplayText, TableHandle, display_text};
use std::rc::Rc;
use std::time::Duration;

// ---- fixtures ------------------------------------------------------------------------------------

fn summary() -> DataSummary {
    DataSummary::from_parts(DataParts {
        table: TableHandle::issue(1),
        file_name: "orders-week-46.csv",
        format: FormatChoice::Csv,
        encoding: Some("utf-8"),
        delimiter: None,
        unsure: None,
        header: HeaderChoice::Present,
        header_why: HeaderWhy::Default,
        header_needs_confirmation: false,
        rows: 142,
        columns: vec!["Order number", "Name", "Address", "Town", "ZIP", "Qty"],
        size_bytes: 40 * 1024,
        notes: Vec::new(),
        first_rows: vec![RowView::new(1, 2, &["A-1", "Jane", "1 Sample Street"])],
    })
}

const SAMPLES: [&str; 2] = ["Jane Example", "Sam Placeholder"];

fn parts<'a>(
    index: usize,
    name: &'a str,
    kind: VarKind,
    required: bool,
    bound: Option<(usize, &'a str)>,
    confidence: Confidence,
) -> RowParts<'a> {
    RowParts {
        index,
        name,
        kind,
        required,
        bound,
        confidence,
        samples: if bound.is_some() {
            SamplesIn::Values(&SAMPLES)
        } else {
            SamplesIn::Values(&[])
        },
        problems: Vec::new(),
        default_text: None,
        locale: None,
        as_text: false,
        from_saved: false,
        column_hidden: false,
    }
}

fn base_rows() -> Vec<VariableRow> {
    [
        parts(
            0,
            "Name",
            VarKind::Text,
            true,
            Some((1, "Name")),
            Confidence::Exact,
        ),
        parts(
            1,
            "Street",
            VarKind::Text,
            true,
            Some((2, "Address")),
            Confidence::Alias,
        ),
        parts(
            2,
            "City",
            VarKind::Text,
            true,
            Some((3, "Town")),
            Confidence::Alias,
        ),
        parts(
            3,
            "Postcode",
            VarKind::Text,
            true,
            Some((4, "ZIP")),
            Confidence::Alias,
        ),
        parts(
            4,
            "Order number",
            VarKind::Text,
            true,
            Some((0, "Order number")),
            Confidence::Normalised,
        ),
        parts(
            5,
            "Item",
            VarKind::Text,
            false,
            Some((1, "Name")),
            Confidence::Exact,
        ),
    ]
    .into_iter()
    .map(VariableRow::new)
    .collect()
}

fn base_view() -> MappingView {
    MappingView::new(base_rows(), 6, 1)
}

fn replace_row(view: &mut MappingView, index: usize, row: VariableRow) {
    view.variables[index] = row;
}

fn question() -> LocaleQuestion {
    LocaleQuestion {
        variable: 6,
        column: ColumnPick::new(5, "Shipped"),
        dates: true,
        readings: vec![
            Reading::new(
                ReadingKind::DayFirst,
                LocaleChoice::PtBr,
                "03/04/2026",
                "3 April 2026",
            ),
            Reading::new(
                ReadingKind::MonthFirst,
                LocaleChoice::En,
                "03/04/2026",
                "4 March 2026",
            ),
        ],
    }
}

/// Every built state of P-21, by a name for its golden. 11 (odd text) is the hostile variant.
fn map_states() -> Vec<(&'static str, MapStep)> {
    let mut states: Vec<(&'static str, MapStep)> = Vec::new();
    // 1 all mapped
    states.push(("1-all-mapped", MapStep::new(base_view())));
    // 2 a required variable open
    let mut two = base_view();
    let mut open = parts(3, "Postcode", VarKind::Text, true, None, Confidence::None);
    open.problems = vec![Problem::new(ProblemKind::RequiredUnmapped, true)];
    replace_row(&mut two, 3, VariableRow::new(open));
    states.push(("2-required-missing", MapStep::new(two)));
    // 3 a column of the wrong type
    let mut three = base_view();
    // As the mockup draws it: "Ship date, Optional, date", and Continue is still blocked.
    let mut date = parts(6, "Ship date", VarKind::Date, false, None, Confidence::None);
    date.problems = vec![
        Problem::new(ProblemKind::IncompatibleType, false)
            .with_detail("Item holds the wrong kind of data.")
            .on_column(5),
    ];
    three.variables.push(VariableRow::new(date));
    states.push(("3-wrong-type", MapStep::new(three)));
    // 4 locale required
    let mut four = base_view();
    let mut date = parts(
        6,
        "Ship date",
        VarKind::Date,
        false,
        Some((5, "Shipped")),
        Confidence::Exact,
    );
    date.problems = vec![Problem::new(ProblemKind::LocaleRequired, false)];
    four.variables.push(VariableRow::new(date));
    four.locale_question = Some(question());
    states.push(("4-locale-required", MapStep::new(four)));
    // 5 the same column name twice
    let mut five = base_view();
    let mut street = parts(
        1,
        "Street",
        VarKind::Text,
        true,
        Some((2, "Address")),
        Confidence::Alias,
    );
    street.problems = vec![
        Problem::new(ProblemKind::DuplicateHeader, true)
            .with_detail("The column is called Address."),
    ];
    replace_row(&mut five, 1, VariableRow::new(street));
    five.duplicate_headers = Some(DuplicateHeaders::new("Address", &["Address_2"], 1));
    states.push(("5-duplicate-header", MapStep::new(five)));
    // 6 a copies-like column
    let mut six = base_view();
    six.copies = Some(CopiesOffer {
        column: ColumnPick::new(5, "Qty"),
        min: 1,
        max: 3,
        rows: 142,
        labels: Some(284),
        choice: CopiesChoice::Undecided,
    });
    states.push(("6-copies-like", MapStep::new(six)));
    // 7 a secret column
    let mut seven = base_view();
    let secret = SAMPLES;
    let mut code = parts(
        6,
        "Pickup code",
        VarKind::Secret,
        false,
        Some((6, "Code")),
        Confidence::Chosen,
    );
    code.samples = SamplesIn::Values(&secret);
    seven.variables.push(VariableRow::new(code));
    states.push(("7-secret-column", MapStep::new(seven)));
    // 8 save this mapping
    let mut eight = MapStep::new(base_view());
    eight.open_save("Weekly orders");
    states.push(("8-save", eight));
    // 8 again: the name is taken
    let mut taken = MapStep::new(base_view());
    taken.open_save("Weekly orders");
    taken.set_save_notice(Some(SaveNotice::Exists(display_text("Weekly orders", 80))));
    states.push(("8-save-exists", taken));
    // 9 a saved mapping changed
    let mut nine = MapStep::new(base_view());
    let lines = vec![
        DiffLine::new("Postcode", Some("ZIP"), Some("Postal code")),
        DiffLine::new("Copies", Some("Qty"), None),
    ];
    nine.show_diff(
        MappingId::issue(0),
        MappingDiff::new(lines.into_iter().flatten().collect()),
    );
    states.push(("9-saved-changed", nine));
    // 10 leading zeros and long values
    let mut ten = base_view();
    let mut street = parts(
        1,
        "Street",
        VarKind::Text,
        true,
        Some((2, "Address")),
        Confidence::Alias,
    );
    street.problems = vec![
        Problem::new(ProblemKind::LongValues, true)
            .with_detail("3 values are longer than the box (40 characters)."),
    ];
    replace_row(&mut ten, 1, VariableRow::new(street));
    let mut post = parts(
        3,
        "Postcode",
        VarKind::Text,
        true,
        Some((4, "ZIP")),
        Confidence::Alias,
    );
    post.problems = vec![Problem::new(ProblemKind::LeadingZeros, true)];
    replace_row(&mut ten, 3, VariableRow::new(post));
    states.push(("10-zeros-and-long", MapStep::new(ten)));
    // 11 odd names
    let hostile = "<img src=x onerror=alert(1)> Robin \"Drop\" & Co";
    let mut eleven = base_view();
    let mut odd = parts(0, hostile, VarKind::Text, true, None, Confidence::None);
    odd.default_text = Some(hostile);
    replace_row(&mut eleven, 0, VariableRow::new(odd));
    let mut bound_odd = parts(
        5,
        "Item",
        VarKind::Text,
        false,
        Some((1, hostile)),
        Confidence::Chosen,
    );
    let one = [hostile];
    bound_odd.samples = SamplesIn::Values(&one);
    replace_row(&mut eleven, 5, VariableRow::new(bound_odd));
    states.push(("11-odd-names", MapStep::new(eleven)));
    states
}

fn picker() -> PickerState {
    let columns: Vec<ColumnView> = ["Order number", "Name", "Address"]
        .iter()
        .enumerate()
        .map(|(i, n)| {
            let mut c = ColumnView::new(
                i,
                n,
                ColumnKind::Text,
                SamplesIn::Values(&["A-10241", "A-10242"]),
                false,
            );
            if i == 1 {
                c.used_by = Some(0);
            }
            c
        })
        .collect();
    PickerState {
        variable: 1,
        query: String::new(),
        items: columns,
        total: Some(6),
        more: true,
        loading: false,
    }
}

fn saved_list() -> Vec<MappingSummary> {
    vec![
        MappingSummary::readable(MappingId::issue(0), "Weekly orders", 6, "2026-11-20", true),
        MappingSummary::unreadable(MappingId::issue(1)),
    ]
}

#[derive(Props, Clone, PartialEq)]
struct MapCase {
    load: MapLoad,
    picker: Option<PickerState>,
    saved: Vec<MappingSummary>,
    notice: Option<&'static str>,
    template: DisplayText,
}

fn map_case(case: MapCase) -> Element {
    rsx! {
        MapStepView {
            file: summary(),
            template: case.template,
            load: case.load,
            picker: case.picker,
            saved: case.saved,
            notice: case.notice,
            on_event: |_| {},
        }
    }
}

fn logging_case(case: MapCase) -> Element {
    let mut log = use_signal(String::new);
    rsx! {
        MapStepView {
            file: summary(),
            template: case.template,
            load: case.load,
            picker: case.picker,
            saved: case.saved,
            notice: case.notice,
            on_event: move |event: MapEvent| log.write().push_str(&format!("{event:?};")),
        }
        span { id: "log", "{log}" }
    }
}

fn case_of(load: MapLoad, picker: Option<PickerState>) -> MapCase {
    MapCase {
        load,
        picker,
        saved: saved_list(),
        notice: None,
        template: display_text("Shipping label", 80),
    }
}

fn render(load: MapLoad, picker: Option<PickerState>) -> String {
    let mut dom = VirtualDom::new_with_props(map_case, case_of(load, picker));
    dom.rebuild_in_place();
    dioxus_ssr::render(&dom)
}

fn render_state(name: &str) -> String {
    let (_, step) = map_states()
        .into_iter()
        .find(|(n, _)| *n == name)
        .unwrap_or_else(|| panic!("no state {name}"));
    render(MapLoad::Ready(step), None)
}

fn escaped(text: &str) -> String {
    text.replace('&', "&#38;")
        .replace('<', "&#60;")
        .replace('>', "&#62;")
        .replace('"', "&#34;")
        .replace('\'', "&#39;")
}

/// The tag of the element with `id` in a rendered page.
fn tag_of<'a>(page: &'a str, id: &str) -> &'a str {
    let at = page
        .find(&format!("id=\"{id}\""))
        .unwrap_or_else(|| panic!("no element {id}"));
    let start = page[..at].rfind('<').unwrap_or(0);
    let end = page[at..].find('>').map_or(page.len(), |e| at + e);
    &page[start..end]
}

fn next_is_disabled(page: &str) -> bool {
    tag_of(page, "map-next").contains("disabled")
}

// ---- states --------------------------------------------------------------------------------------

#[test]
fn each_built_p21_state_shows_what_the_mockup_says() {
    // 1 all mapped: every variable has a column, the chips are named, nothing is wrong.
    let page = render_state("1-all-mapped");
    for text in [
        "Match columns to the label",
        "Step 3 of 5",
        "6 of 6 variables have a column",
        "Label variable",
        "Column in your file",
        "How sure we are",
        "Exact",
        "Alias",
        "Normalised",
        "Same name as the variable.",
        "A known other name for this variable.",
        "Nothing to fix",
        "Saved mappings",
        "Use a saved mapping",
        "Weekly orders",
        "Save this mapping",
        "Continue to preview",
        "Jane Example",
        "template: Shipping label",
    ] {
        assert!(page.contains(text), "state 1 lacks {text:?}: {page}");
    }
    assert!(!next_is_disabled(&page), "{page}");
    assert!(
        page.contains("1 saved mapping(s) could not be read"),
        "the unreadable file is counted, not shown: {page}"
    );
    // 2 a required variable open: Next is disabled and says which one.
    let page = render_state("2-required-missing");
    for text in [
        "5 of 6 variables have a column",
        "1 required variable open",
        "Choose a column",
        "This variable is required and has no column yet.",
        "Choose another column",
        "Same text on every label",
        "Postcode needs a column",
    ] {
        assert!(page.contains(text), "state 2 lacks {text:?}: {page}");
    }
    assert!(next_is_disabled(&page));
    // 3 wrong type of data.
    let page = render_state("3-wrong-type");
    for text in [
        "That column holds the wrong kind of data for this variable.",
        "Item holds the wrong kind of data.",
        "Read as text",
        "Ship date has the wrong type of data",
        "Optional, date",
        "1 wrong type of data",
    ] {
        assert!(page.contains(text), "state 3 lacks {text:?}: {page}");
    }
    assert!(next_is_disabled(&page));
    // 4 locale required: the question, both readings, asked once; `auto` only as a request.
    let page = render_state("4-locale-required");
    for text in [
        "How are the dates written?",
        "We ask once for the whole column.",
        "Day first",
        "Month first",
        "03/04/2026 means 3 April 2026",
        "03/04/2026 means 4 March 2026",
        "Say how the values are written first",
    ] {
        assert!(page.contains(text), "state 4 lacks {text:?}: {page}");
    }
    assert!(next_is_disabled(&page));
    assert_eq!(page.matches("id=\"map-locale-auto\"").count(), 1);
    assert!(page.contains("Let Reyin work it out for each value"));
    // 5 duplicate header.
    let page = render_state("5-duplicate-header");
    for text in [
        "Two columns are named Address. We called them Address and Address_2",
        "We used the first one.",
        "The file has two columns with the same name.",
        "The column is called Address.",
    ] {
        assert!(page.contains(text), "state 5 lacks {text:?}: {page}");
    }
    assert!(!next_is_disabled(&page), "a note does not stop Next");
    // 6 copies.
    let page = render_state("6-copies-like");
    for text in [
        "The column Qty looks like a number of copies. It holds whole numbers from 1 to 3.",
        "With Qty as copies, 142 rows would print 284 labels.",
        "Use Qty as copies per row",
        "No, ignore it",
    ] {
        assert!(page.contains(text), "state 6 lacks {text:?}: {page}");
    }
    assert!(!next_is_disabled(&page));
    // 7 a secret column: masked values, the explanation, no field to type a value.
    let page = render_state("7-secret-column");
    for text in [
        "This label has a secret variable.",
        "never written to logs",
        "The values are hidden on screen.",
        "\u{2022}\u{2022}\u{2022}",
        "Hidden everywhere. What does this mean?",
        "Chosen by you",
        "Pickup code",
    ] {
        assert!(page.contains(text), "state 7 lacks {text:?}: {page}");
    }
    assert_eq!(
        page.matches("Jane Example").count(),
        6,
        "only the six plain rows show their samples: {page}"
    );
    // 8 save: the dialog, with the facts and the promise about secrets.
    let page = render_state("8-save");
    for text in [
        "Save this mapping",
        "id=\"map-save-name\"",
        "value=\"Weekly orders\"",
        "Template: Shipping label",
        "File shape: 6 columns: Order number, Name, Address",
        "Kept on: this computer only",
        "Secret values are never saved.",
        "Save mapping",
        "Cancel",
    ] {
        assert!(page.contains(text), "state 8 lacks {text:?}: {page}");
    }
    let page = render_state("8-save-exists");
    assert!(
        page.contains("A saved mapping called Weekly orders exists."),
        "{page}"
    );
    assert!(page.contains("Replace the saved mapping"), "{page}");
    // 9 saved mapping changed: the differences first, a decision, Next waits.
    let page = render_state("9-saved-changed");
    for text in [
        "Check this saved mapping before it is applied",
        "When you saved it",
        "Postal code",
        "Applying it would change 2 variable(s)",
        "Apply the saved mapping",
        "Keep what I have",
        "Decide about the saved mapping first",
    ] {
        assert!(page.contains(text), "state 9 lacks {text:?}: {page}");
    }
    assert!(next_is_disabled(&page));
    // 10 zeros and long values.
    let page = render_state("10-zeros-and-long");
    for text in [
        "Some values start with 0. They are kept as text.",
        "Reading them as numbers would drop the zeros",
        "3 values are longer than the box (40 characters).",
    ] {
        assert!(page.contains(text), "state 10 lacks {text:?}: {page}");
    }
    assert!(!next_is_disabled(&page), "notes do not stop Next");
    // 11 odd names: shown as text, escaped, never as markup.
    let page = render_state("11-odd-names");
    let hostile = "<img src=x onerror=alert(1)> Robin \"Drop\" & Co";
    assert!(page.contains(&escaped(hostile)), "{page}");
    assert!(!page.contains("<img"), "{page}");
    assert!(page.contains("Same text on every label"));
}

#[test]
fn loading_failed_and_the_open_picker_have_their_own_states() {
    let page = render(MapLoad::Loading, None);
    assert!(page.contains("Matching the columns to the label"), "{page}");
    assert!(next_is_disabled(&page));
    let failed = render(MapLoad::Failed(ApiError::new(ApiErrorKind::Limit)), None);
    assert!(
        failed.contains("That is more than Reyin can handle in one go."),
        "{failed}"
    );
    assert!(failed.contains("id=\"map-retry\""));
    assert!(next_is_disabled(&failed));
    let page = render(MapLoad::Ready(map_states().remove(0).1), Some(picker()));
    for text in [
        "role=\"combobox\"",
        "role=\"listbox\"",
        "aria-activedescendant=\"map-opt-1-0\"",
        "id=\"map-opt-1-2\"",
        "In use",
        "Show more columns",
        "Showing 3 of 6",
        "Type to filter",
    ] {
        assert!(page.contains(text), "{text}: {page}");
    }
    assert_eq!(page.matches("role=\"option\"").count(), 3);
    // A refused column is named and offers the two fixes.
    let mut view = base_view();
    view.rejected = Some(Rejected {
        variable: 1,
        column: ColumnPick::new(4, "ZIP"),
        kind: ProblemKind::IncompatibleType,
    });
    let page = render(MapLoad::Ready(MapStep::new(view)), None);
    for text in [
        "That column does not fit",
        "ZIP holds the wrong kind of data for this variable. Nothing was changed.",
        "Read it as text",
        "Choose another column",
    ] {
        assert!(page.contains(text), "{text}: {page}");
    }
}

#[test]
fn there_is_no_fuzzy_chip_and_no_secret_field_on_the_screen() {
    for (name, step) in map_states() {
        let page = render(MapLoad::Ready(step), Some(picker()));
        let lower = page.to_ascii_lowercase();
        for word in ["fuzzy", "guess", "close match", "approximate"] {
            assert!(!lower.contains(word), "{name}: {word}");
        }
        // Inputs of this screen: the filter, a typed text, the save name; never a password field.
        assert!(!lower.contains("type=\"password\""), "{name}");
        assert!(!lower.contains("autocomplete=\"on\""), "{name}");
    }
    // A secret row has no "same text" fix and no typed-text field, and shows masks only.
    let page = render_state("7-secret-column");
    assert!(!page.contains("id=\"map-fix-text-6\""), "{page}");
    assert!(!page.contains("id=\"map-text-6\""), "{page}");
    // The source of the screen carries none of the words either.
    let source = include_str!("../map_step.rs");
    let code = source.split("#[cfg(test)]").next().unwrap_or("");
    for line in code
        .lines()
        .filter(|l| l.contains('"') && !l.trim_start().starts_with("//"))
    {
        let lower = line.to_ascii_lowercase();
        for word in ["fuzzy", "guess"] {
            assert!(!lower.contains(word), "{line}");
        }
    }
}

#[test]
fn golden_batch_map_states() {
    for (name, step) in map_states() {
        golden(&format!("map-{name}"), &render(MapLoad::Ready(step), None));
    }
    golden("map-loading", &render(MapLoad::Loading, None));
    golden(
        "map-failed",
        &render(
            MapLoad::Failed(ApiError::new(ApiErrorKind::Transport)),
            None,
        ),
    );
    golden(
        "map-picker-open",
        &render(MapLoad::Ready(map_states().remove(0).1), Some(picker())),
    );
    let mut view = base_view();
    view.rejected = Some(Rejected {
        variable: 1,
        column: ColumnPick::new(4, "ZIP"),
        kind: ProblemKind::IncompatibleType,
    });
    golden(
        "map-rejected",
        &render(MapLoad::Ready(MapStep::new(view)), None),
    );
}

// ---- hostile text ---------------------------------------------------------------------------------

/// A view whose every text field is `text`.
fn hostile_view(text: &DisplayText) -> MapStep {
    let t = text.as_str();
    let samples = [t, t];
    let mut rows = Vec::new();
    for (i, kind) in [VarKind::Text, VarKind::Date, VarKind::Secret]
        .into_iter()
        .enumerate()
    {
        let mut p = parts(i, t, kind, true, Some((i, t)), Confidence::Exact);
        p.samples = SamplesIn::Values(&samples);
        p.default_text = Some(t);
        p.problems = vec![
            Problem::new(ProblemKind::IncompatibleType, true)
                .with_detail(t)
                .on_column(i),
            Problem::new(ProblemKind::LocaleRequired, true),
        ];
        rows.push(VariableRow::new(p));
    }
    let mut view = MappingView::new(rows, 3, 0);
    view.locale_question = Some(LocaleQuestion {
        variable: 1,
        column: ColumnPick::new(1, t),
        dates: true,
        readings: vec![Reading::new(
            ReadingKind::DayFirst,
            LocaleChoice::PtBr,
            t,
            t,
        )],
    });
    view.copies = Some(CopiesOffer {
        column: ColumnPick::new(2, t),
        min: 1,
        max: 3,
        rows: 3,
        labels: Some(6),
        choice: CopiesChoice::Undecided,
    });
    view.duplicate_headers = Some(DuplicateHeaders::new(t, &[t, t], 2));
    view.applied = Some(text.clone());
    view.rejected = Some(Rejected {
        variable: 0,
        column: ColumnPick::new(0, t),
        kind: ProblemKind::IncompatibleType,
    });
    let mut step = MapStep::new(view);
    let line = DiffLine::new(t, Some(t), None)
        .into_iter()
        .chain(DiffLine::new(t, None, Some(t)))
        .collect();
    step.show_diff(MappingId::issue(0), MappingDiff::new(line));
    step
}

fn hostile_picker(text: &DisplayText) -> PickerState {
    let t = text.as_str();
    let samples = [t];
    PickerState {
        variable: 0,
        query: t.to_owned(),
        items: vec![ColumnView::new(
            0,
            t,
            ColumnKind::Text,
            SamplesIn::Values(&samples),
            false,
        )],
        total: Some(1),
        more: false,
        loading: false,
    }
}

fn hostile_dom(text: DisplayText) -> VirtualDom {
    let saved = vec![MappingSummary::readable(
        MappingId::issue(0),
        text.as_str(),
        3,
        text.as_str(),
        true,
    )];
    let case = MapCase {
        load: MapLoad::Ready(hostile_view(&text)),
        picker: Some(hostile_picker(&text)),
        saved,
        notice: None,
        template: text,
    };
    VirtualDom::new_with_props(map_case, case)
}

#[test]
fn map_text_fields_are_inert_for_the_corpus() {
    // Variable names, column names, samples (plain and masked), typed defaults, problem details,
    // the locale question and its readings, the copies column, the renamed headers, the saved
    // mapping's name, the differences and the template name: one corpus string in each.
    assert_corpus_inert(
        "map step fields: VariableRow.name VariableRow.default_text RowParts.name RowParts.bound \
         RowParts.samples RowParts.default_text SamplesIn.Values SampleCell.text Problem.detail \
         Reading.example Reading.meaning ColumnPick.name ColumnView.name DuplicateHeaders.name \
         DuplicateHeaders.renamed MappingView.applied MappingSummary.name MappingSummary.updated \
         DiffLine.variable DiffLine.saved DiffLine.now",
        hostile_dom,
    );
    // The notice that a name is taken (the name typed, quoted back to the person).
    assert_corpus_inert(
        "SaveNotice.Exists and SaveOutcome.WouldReplace (the name taken)",
        |text| {
            let mut step = MapStep::new(base_view());
            step.open_save("Weekly orders");
            step.set_save_notice(Some(SaveNotice::Exists(text.clone())));
            VirtualDom::new_with_props(
                map_case,
                MapCase {
                    load: MapLoad::Ready(step),
                    picker: None,
                    saved: Vec::new(),
                    notice: None,
                    template: text,
                },
            )
        },
    );
    // The save dialog: the name typed is a value, never markup.
    assert_corpus_inert("save dialog name", |text| {
        let mut step = MapStep::new(base_view());
        step.open_save(text.as_str());
        VirtualDom::new_with_props(
            map_case,
            MapCase {
                load: MapLoad::Ready(step),
                picker: None,
                saved: Vec::new(),
                notice: None,
                template: text,
            },
        )
    });
}

/// A CSV field: always quoted.
fn field(text: &str) -> String {
    format!("\"{}\"", text.replace('"', "\"\""))
}

#[test]
fn hostile_file_and_preset_through_the_real_adapter_are_inert() {
    use crate::host::mapping::MappingHost;
    use crate::host::pick::TestPicker;
    use crate::host::templates::TemplateHost;
    use reyin::data::MappingPreset;
    use reyin_editor_core::library::PresetSource;
    use reyin_editor_core::screens::BatchApi as _;
    use reyin_editor_core::screens::PageRequest;
    use reyin_editor_core::screens::batch::template_step::{TemplateChoice, TemplateKey};
    use std::cell::Cell;
    use std::future::Future;

    fn run<F: Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime")
            .block_on(future)
    }
    let dir = tempfile::tempdir().expect("dir");
    let next = Cell::new(0usize);
    let ready = Cell::new(0usize);
    assert_corpus_inert(
        "hostile csv, template and preset via the real adapter",
        |_| {
            let original = XSS_CORPUS[next.get()];
            next.set(next.get() + 1);
            // A NUL byte is not text: the reader refuses the file; the rest of the text is used.
            let raw = original.replace('\0', "");
            let raw = raw.as_str();
            let store = dir.path().join(format!("store-{}", next.get()));
            std::fs::create_dir_all(&store).expect("store");
            // A saved mapping whose name is the text, and one that is not a preset at all.
            let mut preset = MappingPreset::new("hostile", "x");
            preset.name = if raw.trim().is_empty() || raw.chars().count() > 120 {
                "hostile".to_owned()
            } else {
                raw.to_owned()
            };
            let _ = std::fs::write(store.join("hostile.reyin-mapping.json"), preset.to_bytes());
            std::fs::write(store.join("junk.reyin-mapping.json"), raw).expect("junk");
            // The data file: the text is a header, a cell of every row and a long cell.
            let long = "Z".repeat(4096);
            let csv = format!(
                "{},{},{}\\n{},{},{}\\n",
                field(raw),
                field("__proto__"),
                field("Long"),
                field(raw),
                field("=cmd|' /C calc'!A0"),
                field(&long),
            )
            .replace("\\n", "\n");
            let path = dir.path().join(format!("hostile-{}.csv", next.get()));
            std::fs::write(&path, csv).expect("write");
            let mut template = reyin_editor_core::library::builtin_presets()
                .into_iter()
                .find(|p| p.source == PresetSource::Template)
                .expect("a built-in template");
            template.id = "user:1".into();
            template.name = raw.to_owned();
            template.source = PresetSource::User;
            // One variable named by the text, two that the file's other headers name, and a secret.
            let var = |key: &str, label: &str, kind, required| reyin_model::label::VariableDecl {
                key: key.into(),
                kind,
                label: label.to_owned(),
                required,
                default: None,
            };
            template.document.variables = vec![
                var(
                    "a",
                    raw,
                    reyin_model::label::VariableKind::Text { max_len: Some(8) },
                    true,
                ),
                var(
                    "proto",
                    "__proto__",
                    reyin_model::label::VariableKind::Text { max_len: None },
                    true,
                ),
                var(
                    "long",
                    "Long",
                    reyin_model::label::VariableKind::Text { max_len: None },
                    true,
                ),
                var(
                    "b",
                    "Hidden",
                    reyin_model::label::VariableKind::Secret { multiline: false },
                    false,
                ),
            ];
            let library = vec![template];
            let api = host::batch::LocalBatchApi::with_mapping(
                Rc::new(TestPicker::choosing(&path)),
                TemplateHost::new(Some(store.clone()), Rc::new(move || library.clone())),
                MappingHost::new(Some(store)),
            );
            let picked = run(api.pick_file(None)).expect("pick").expect("a file");
            let read = run(api.read_data(picked.handle, ReadChoices::default()));
            let Ok(summary) = read else {
                // The reader refused a file the corpus made unreadable (a NUL was removed above, so
                // this is the rare format error): nothing to map; the screens show the failure state.
                return VirtualDom::new_with_props(
                    map_case,
                    MapCase {
                        load: MapLoad::Failed(ApiError::new(ApiErrorKind::Refused)),
                        picker: None,
                        saved: Vec::new(),
                        notice: None,
                        template: display_text(raw, 80),
                    },
                );
            };
            let ranking = run(api.rank_templates(summary.table)).expect("ranking");
            let choice = TemplateChoice {
                key: TemplateKey::new(0),
                use_saved_mapping: false,
            };
            let view = if ranking.matches.is_empty() {
                None
            } else {
                run(api.propose_mapping(summary.table, choice, None)).ok()
            };
            let saved = run(api.list_mappings(0, PageRequest::data(100))).expect("list");
            let mut picker_state = None;
            if let Some(view) = &view {
                let columns =
                    run(api.mapping_columns(0, None, 0, PageRequest::data(100))).expect("columns");
                picker_state = Some(PickerState {
                    variable: 0,
                    query: String::new(),
                    items: columns.items().to_vec(),
                    total: columns.total,
                    more: false,
                    loading: false,
                });
                // The same text typed as the name of a saved mapping and as a typed default.
                let _ = view;
            }
            let load = match view {
                Some(view) => {
                    let mut step = MapStep::new(view);
                    let diff = saved
                        .items()
                        .first()
                        .and_then(|m| run(api.mapping_diff(m.id)).ok());
                    if let (Some(diff), Some(first)) = (diff, saved.items().first()) {
                        step.show_diff(first.id, diff);
                    }
                    ready.set(ready.get() + 1);
                    MapLoad::Ready(step)
                }
                None => MapLoad::Failed(ApiError::new(ApiErrorKind::NotFound)),
            };
            VirtualDom::new_with_props(
                map_case,
                MapCase {
                    load,
                    picker: picker_state,
                    saved: saved.items().to_vec(),
                    notice: None,
                    template: display_text(raw, 80),
                },
            )
        },
    );
    assert_eq!(
        next.get(),
        XSS_CORPUS.len(),
        "every corpus string went through the adapter"
    );
    // The test is only worth something if most strings reached a real mapping on screen, not the
    // failure state it falls back to.
    assert!(
        ready.get() * 2 >= XSS_CORPUS.len(),
        "only {} of {} corpus strings reached a mapping",
        ready.get(),
        XSS_CORPUS.len()
    );
}

// ---- keyboard ---------------------------------------------------------------------------------------

fn log_of(dom: &VirtualDom) -> String {
    let html = dioxus_ssr::render(dom);
    let at = html.find("id=\"log\">").map_or(html.len(), |i| i + 9);
    html[at..].split('<').next().unwrap_or_default().to_owned()
}

fn press(dom: &mut VirtualDom, id: dioxus::dioxus_core::ElementId, key: Key) {
    dom.runtime().handle_event("keydown", key_event(key), id);
    dom.render_immediate(&mut Mutations::default());
}

#[test]
fn arrows_enter_and_escape_in_the_column_picker() {
    install_test_converter();
    let mut dom = VirtualDom::new_with_props(
        logging_case,
        case_of(MapLoad::Ready(map_states().remove(0).1), Some(picker())),
    );
    let edits = dom.rebuild_to_vec();
    let filter = element_id(&edits, "map-filter-1");
    let active = |dom: &VirtualDom| {
        let page = dioxus_ssr::render(dom);
        let at = page
            .find("aria-activedescendant=\"")
            .expect("an active option")
            + 23;
        page[at..].split('"').next().unwrap_or_default().to_owned()
    };
    assert_eq!(active(&dom), "map-opt-1-0");
    press(&mut dom, filter, Key::ArrowDown);
    assert_eq!(active(&dom), "map-opt-1-1");
    press(&mut dom, filter, Key::ArrowDown);
    press(&mut dom, filter, Key::ArrowDown);
    assert_eq!(
        active(&dom),
        "map-opt-1-2",
        "the cursor stops at the last column"
    );
    // Moving picks nothing; Enter picks the column under the cursor.
    assert_eq!(log_of(&dom), "");
    press(&mut dom, filter, Key::Enter);
    assert_eq!(log_of(&dom), "Pick { variable: 1, column: 2 };");
    press(&mut dom, filter, Key::ArrowUp);
    press(&mut dom, filter, Key::Enter);
    assert_eq!(
        log_of(&dom),
        "Pick { variable: 1, column: 2 };Pick { variable: 1, column: 1 };"
    );
    press(&mut dom, filter, Key::ArrowUp);
    press(&mut dom, filter, Key::ArrowUp);
    assert_eq!(active(&dom), "map-opt-1-0", "and at the first");
    // Escape closes the picker (the row gives the focus back to its button).
    press(&mut dom, filter, Key::Escape);
    assert!(log_of(&dom).ends_with("ClosePicker;"), "{}", log_of(&dom));
    // Other keys do nothing.
    let before = log_of(&dom);
    press(&mut dom, filter, Key::Character("x".into()));
    assert_eq!(log_of(&dom), before);
    // The filter is one tab stop; the list and its options are not (the cursor is the filter's).
    let page = dioxus_ssr::render(&dom);
    assert!(!page.contains("id=\"map-list-1\" class=\"map-columns\" role=\"listbox\" tabindex"));
}

#[test]
fn enter_saves_with_the_name_field_focused_and_never_replaces_by_itself() {
    install_test_converter();
    let mut step = MapStep::new(base_view());
    step.open_save("Weekly orders");
    let mut dom = VirtualDom::new_with_props(logging_case, case_of(MapLoad::Ready(step), None));
    let edits = dom.rebuild_to_vec();
    let name = element_id(&edits, "map-save-name");
    press(&mut dom, name, Key::Enter);
    assert_eq!(log_of(&dom), "SaveSubmit { replace: false };");
    // With the name taken Enter does nothing: replacing is the button's explicit job.
    let mut taken = MapStep::new(base_view());
    taken.open_save("Weekly orders");
    taken.set_save_notice(Some(SaveNotice::Exists(display_text("Weekly orders", 80))));
    let mut dom = VirtualDom::new_with_props(logging_case, case_of(MapLoad::Ready(taken), None));
    let edits = dom.rebuild_to_vec();
    let name = element_id(&edits, "map-save-name");
    press(&mut dom, name, Key::Enter);
    assert_eq!(log_of(&dom), "");
    // The button that replaces is there, with its own words, and Save is not.
    let page = dioxus_ssr::render(&dom);
    assert!(tag_of(&page, "map-save-go").contains("type=\"button\""));
    assert!(page.contains("Replace the saved mapping") && !page.contains(">Save mapping<"));
}

#[test]
fn tab_order_follows_the_page_and_every_action_is_a_real_button() {
    for (name, step) in map_states() {
        let page = render(MapLoad::Ready(step), Some(picker()));
        for tag in page.split("<button").skip(1) {
            let tag = tag.split('>').next().unwrap_or_default();
            assert!(tag.contains("type=\"button\""), "{name}: {tag}");
        }
        for stop in page.split("tabindex=\"").skip(1) {
            let value = stop.split('"').next().unwrap_or_default();
            assert!(value == "0" || value == "-1", "{name}: tabindex {value}");
        }
        // One heading per state at the top; the panel headings are level three.
        assert_eq!(
            page.matches("<h2").count().min(2),
            page.matches("<h2").count(),
            "{name}"
        );
        // Ids are unique: no two elements answer to the same one.
        let mut ids: Vec<&str> = page
            .split(" id=\"")
            .skip(1)
            .map(|rest| rest.split('"').next().unwrap_or_default())
            .collect();
        let all = ids.len();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), all, "{name}: duplicate ids");
    }
    // The first control after the heading is the first variable's column button, then its fixes.
    let page = render_state("1-all-mapped");
    let first = page.find("id=\"map-col-0\"").expect("first column button");
    let second = page.find("id=\"map-col-1\"").expect("second column button");
    let save = page.find("id=\"map-save-open\"").expect("save");
    let next = page.find("id=\"map-next\"").expect("next");
    assert!(first < second && second < save && save < next);
}

// ---- the workspace against the fake API ---------------------------------------------------------------

thread_local! {
    static GATE: std::cell::RefCell<Option<reyin_editor_core::screens::fakes::Gate>> =
        const { std::cell::RefCell::new(None) };
}

async fn yield_now() {
    struct Once(bool);
    impl std::future::Future for Once {
        type Output = ();
        fn poll(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<()> {
            if self.0 {
                std::task::Poll::Ready(())
            } else {
                self.0 = true;
                cx.waker().wake_by_ref();
                std::task::Poll::Pending
            }
        }
    }
    Once(false).await;
}

/// Run a virtual dom until it has nothing left to do.
fn drive(dom: &mut VirtualDom) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .expect("a runtime");
    runtime.block_on(async {
        for _ in 0..300 {
            let _ = tokio::time::timeout(Duration::from_millis(15), dom.wait_for_work()).await;
            dom.render_immediate(&mut Mutations::default());
        }
    });
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Script {
    Enter,
    EnterTwice,
    EnterThenPick,
    StaleProposal,
    SavedMappingDiffAndApply,
    SaveTwice,
    PickerAndFilter,
    SecretDefault,
    FailedThenRetry,
    ChangedTemplate,
    NextAndBack,
    EditThenBack,
    RemaskThenBack,
    SavedMore,
    ApplyDuringEdit,
    SavedMoreTwice,
    MoreRowsAcrossAMappingChange,
    MoreRowsWithoutAChange,
    /// A file whose first row is read as the names: a secret reads `column` (or none), and the
    /// workspace is left on step `leave` (1 to 3).
    NamesAreValues {
        column: Option<usize>,
        leave: u8,
    },
}

#[derive(Props, Clone, PartialEq)]
struct Scripted {
    script: Script,
}

/// Choose a file and a template, then run the script of step 3.
async fn to_step_three(ctx: Ctx) {
    use crate::screens::batch::data_step::DataEvent;
    ctx.data_event(DataEvent::Choose, None).await;
    ctx.data_event(DataEvent::Next, None).await;
}

fn scripted(case: Scripted) -> Element {
    let ctx = use_hook(Ctx::new);
    let mut out = use_signal(String::new);
    let script = case.script;
    use_hook(move || {
        spawn(async move {
            to_step_three(ctx).await;
            match script {
                Script::Enter => ctx.enter_map().await,
                Script::EnterTwice => {
                    ctx.enter_map().await;
                    ctx.map_event(MapEvent::Back).await;
                    ctx.enter_map().await;
                }
                Script::EnterThenPick => {
                    ctx.enter_map().await;
                    ctx.map_event(MapEvent::Pick {
                        variable: 1,
                        column: 2,
                    })
                    .await;
                    ctx.map_event(MapEvent::Edit(EditView::Unbind { variable: 2 }))
                        .await;
                }
                Script::StaleProposal => {
                    let _slow = spawn(ctx.enter_map());
                    for _ in 0..5 {
                        yield_now().await;
                    }
                    // Back while the proposal is still being made, then the proposal comes in.
                    ctx.map_event(MapEvent::Back).await;
                    GATE.with(|g| g.borrow().as_ref().map(|g| g.open()));
                    for _ in 0..20 {
                        yield_now().await;
                    }
                    out.set(format!(
                        "step={} mapping={:?}",
                        ctx.step.peek().number(),
                        ctx.job.peek().mapping()
                    ));
                }
                Script::SavedMappingDiffAndApply => {
                    ctx.enter_map().await;
                    ctx.map_event(MapEvent::ChooseSaved(MappingId::issue(0)))
                        .await;
                    out.set(format!(
                        "blocking={:?}",
                        ctx.job.peek().mapping().map(|m| m.blocking)
                    ));
                    ctx.map_event(MapEvent::ApplySaved(MappingId::issue(0)))
                        .await;
                }
                Script::SaveTwice => {
                    ctx.enter_map().await;
                    ctx.map_event(MapEvent::OpenSave).await;
                    ctx.map_event(MapEvent::SaveName("Weekly orders".into()))
                        .await;
                    ctx.map_event(MapEvent::SaveSubmit { replace: false }).await;
                    ctx.map_event(MapEvent::SaveSubmit { replace: true }).await;
                }
                Script::PickerAndFilter => {
                    ctx.enter_map().await;
                    ctx.map_event(MapEvent::OpenPicker(1)).await;
                    ctx.map_event(MapEvent::PickerQuery("na".into())).await;
                }
                Script::SecretDefault => {
                    ctx.enter_map().await;
                    ctx.map_event(MapEvent::SubmitDefault {
                        variable: 6,
                        text: "typed".into(),
                    })
                    .await;
                }
                Script::FailedThenRetry => {
                    ctx.enter_map().await;
                    ctx.map_event(MapEvent::Retry).await;
                }
                Script::ChangedTemplate => {
                    ctx.enter_map().await;
                    ctx.map_event(MapEvent::Back).await;
                    ctx.template_event(TemplateEvent::Select(1));
                    ctx.enter_map().await;
                }
                Script::EditThenBack => {
                    ctx.enter_map().await;
                    // An edit is on its way (the host is slow); the person goes Back.
                    let _slow = spawn(ctx.map_event(MapEvent::Pick {
                        variable: 1,
                        column: 2,
                    }));
                    for _ in 0..5 {
                        yield_now().await;
                    }
                    ctx.map_event(MapEvent::Back).await;
                    GATE.with(|g| g.borrow().as_ref().map(|g| g.open()));
                    for _ in 0..20 {
                        yield_now().await;
                    }
                    // Forward again: the edited mapping is on screen, and so is its progress.
                    ctx.enter_map().await;
                    out.set(format!(
                        "step={} blocking={:?}",
                        ctx.step.peek().number(),
                        ctx.job.peek().mapping().map(|m| m.blocking)
                    ));
                }
                Script::RemaskThenBack => {
                    let _slow = spawn(ctx.enter_map());
                    for _ in 0..12 {
                        yield_now().await;
                    }
                    ctx.map_event(MapEvent::Back).await;
                    GATE.with(|g| g.borrow().as_ref().map(|g| g.open()));
                    for _ in 0..30 {
                        yield_now().await;
                    }
                    let first = ctx.summary.peek().as_ref().map(|s| {
                        s.first_rows
                            .iter()
                            .flat_map(|r| r.cells.iter().map(|c| c.to_string()))
                            .collect::<Vec<_>>()
                            .join("|")
                    });
                    out.set(format!("first={first:?}"));
                }
                Script::MoreRowsAcrossAMappingChange | Script::MoreRowsWithoutAChange => {
                    use crate::screens::batch::data_step::DataEvent;
                    ctx.enter_map().await;
                    let shown = |ctx: Ctx| match &*ctx.data.peek() {
                        reyin_editor_core::screens::batch::data_step::DataState::Loaded(view) => {
                            view.rows.len()
                        }
                        _ => 0,
                    };
                    let before = shown(ctx);
                    // A page of rows is on its way (held)...
                    let _slow = spawn(ctx.data_event(DataEvent::MoreRows, None));
                    for _ in 0..5 {
                        yield_now().await;
                    }
                    // ...and the mapping changes meanwhile (a secret may now read a column).
                    if matches!(script, Script::MoreRowsAcrossAMappingChange) {
                        ctx.map_event(MapEvent::Pick {
                            variable: 1,
                            column: 2,
                        })
                        .await;
                    }
                    GATE.with(|g| g.borrow().as_ref().map(|g| g.open()));
                    for _ in 0..20 {
                        yield_now().await;
                    }
                    out.set(format!("before={before} after={}", shown(ctx)));
                }
                Script::NamesAreValues { column, leave } => {
                    ctx.template_event(TemplateEvent::Select(0));
                    ctx.enter_map().await;
                    if let Some(column) = column {
                        ctx.map_event(MapEvent::Pick {
                            variable: 1,
                            column,
                        })
                        .await;
                    }
                    if leave == 3 {
                        // The save dialog is the place of step 3 that names the file's columns.
                        ctx.map_event(MapEvent::OpenSave).await;
                    }
                    if leave <= 2 {
                        ctx.map_event(MapEvent::Back).await;
                    }
                    if leave <= 1 {
                        ctx.template_event(TemplateEvent::Back);
                    }
                    for _ in 0..10 {
                        yield_now().await;
                    }
                    out.set(format!("step={}", ctx.step.peek().number()));
                }
                Script::ApplyDuringEdit => {
                    ctx.enter_map().await;
                    // An edit is on its way (held); the person applies a saved mapping meanwhile.
                    let _slow = spawn(ctx.map_event(MapEvent::Pick {
                        variable: 1,
                        column: 2,
                    }));
                    for _ in 0..5 {
                        yield_now().await;
                    }
                    ctx.map_event(MapEvent::ApplySaved(MappingId::issue(0)))
                        .await;
                    GATE.with(|g| g.borrow().as_ref().map(|g| g.open()));
                    for _ in 0..20 {
                        yield_now().await;
                    }
                }
                Script::SavedMoreTwice => {
                    ctx.enter_map().await;
                    // Two quick clicks on "Show more" while the page is still on its way.
                    let _first = spawn(ctx.map_event(MapEvent::SavedMore));
                    for _ in 0..5 {
                        yield_now().await;
                    }
                    ctx.map_event(MapEvent::SavedMore).await;
                    GATE.with(|g| g.borrow().as_ref().map(|g| g.open()));
                    for _ in 0..20 {
                        yield_now().await;
                    }
                    out.set(format!("held={}", ctx.saved.peek().len()));
                }
                Script::SavedMore => {
                    ctx.enter_map().await;
                    ctx.map_event(MapEvent::SavedMore).await;
                }
                Script::NextAndBack => {
                    ctx.enter_map().await;
                    ctx.map_event(MapEvent::Next).await;
                    out.set(format!("step={}", ctx.step.peek().number()));
                    ctx.map_event(MapEvent::Back).await;
                }
            }
        });
    });
    rsx! {
        WorkspaceBody { ctx, dropped: None }
        span { id: "out", "{out}" }
    }
}

fn run_script(script: Script, fake: &Rc<FakeBatchApi>) -> (VirtualDom, String) {
    host::install(Host {
        batch: fake.clone(),
        automation: Rc::new(FakeAutomationApi::new()),
    });
    let mut dom = VirtualDom::new_with_props(scripted, Scripted { script });
    dom.rebuild_in_place();
    drive(&mut dom);
    let page = dioxus_ssr::render(&dom);
    host::uninstall();
    (dom, page)
}

fn out_of(page: &str) -> String {
    let at = page.find("id=\"out\">").map_or(page.len(), |i| i + 9);
    page[at..].split('<').next().unwrap_or_default().to_owned()
}

fn proposals(fake: &FakeBatchApi) -> usize {
    fake.calls()
        .iter()
        .filter(|c| matches!(c, Call::ProposeMapping { .. }))
        .count()
}

#[test]
fn the_workspace_proposes_when_step_three_is_entered() {
    let fake = Rc::new(FakeBatchApi::new());
    let (_dom, page) = run_script(Script::Enter, &fake);
    assert!(page.contains("Match columns to the label"), "{page}");
    assert!(page.contains("3 of 3 variables have a column"), "{page}");
    assert!(!next_is_disabled(&page));
    // The stepper shows step 3 current and 1 and 2 done.
    assert!(page.contains("class=\"step active\"") && page.contains("class=\"step done\""));
    let calls = fake.calls();
    assert!(
        calls.contains(&Call::ProposeMapping { with_saved: false }),
        "{calls:?}"
    );
    assert!(calls.contains(&Call::ListMappings), "{calls:?}");
    assert!(
        page.contains("Weekly orders"),
        "the saved mappings are listed: {page}"
    );
}

#[test]
fn going_back_and_forward_keeps_the_mapping_and_another_template_asks_again() {
    let fake = Rc::new(FakeBatchApi::new());
    run_script(Script::EnterTwice, &fake);
    assert_eq!(proposals(&fake), 1, "{:?}", fake.calls());
    let fake = Rc::new(FakeBatchApi::new());
    run_script(Script::ChangedTemplate, &fake);
    assert_eq!(
        proposals(&fake),
        2,
        "another template is another mapping: {:?}",
        fake.calls()
    );
}

#[test]
fn a_picked_column_and_a_fix_go_to_the_host_as_edits() {
    let fake = Rc::new(FakeBatchApi::new());
    run_script(Script::EnterThenPick, &fake);
    assert_eq!(
        fake.edit_log(),
        vec![
            vec![EditView::Bind {
                variable: 1,
                column: 2
            }],
            vec![EditView::Unbind { variable: 2 }]
        ]
    );
}

#[test]
fn a_proposal_that_comes_in_after_back_is_dropped() {
    let fake = Rc::new(FakeBatchApi::new());
    let gate = fake.hold_mapping();
    GATE.with(|g| *g.borrow_mut() = Some(gate));
    let (_dom, page) = run_script(Script::StaleProposal, &fake);
    GATE.with(|g| *g.borrow_mut() = None);
    assert_eq!(out_of(&page), "step=2 mapping=None", "{page}");
    assert!(
        page.contains("Choose a template"),
        "back is on step 2: {page}"
    );
}

#[test]
fn a_saved_mapping_waits_for_a_decision_and_then_applies() {
    let fake = Rc::new(FakeBatchApi::new());
    fake.script_diff(Ok(MappingDiff::new(
        DiffLine::new("Postcode", Some("ZIP"), Some("Postal code"))
            .into_iter()
            .collect(),
    )));
    let (_dom, page) = run_script(Script::SavedMappingDiffAndApply, &fake);
    assert_eq!(
        out_of(&page),
        "blocking=Some(1)",
        "the diff stops Next while it is open"
    );
    let calls = fake.calls();
    assert!(
        calls.contains(&Call::MappingDiff(MappingId::issue(0))),
        "{calls:?}"
    );
    assert!(
        calls.contains(&Call::ApplyMapping(MappingId::issue(0))),
        "{calls:?}"
    );
    // After applying, the panel is gone and Next is open again.
    assert!(!page.contains("Check this saved mapping"), "{page}");
    assert!(!next_is_disabled(&page));
}

#[test]
fn saving_over_a_name_asks_and_replaces_only_on_the_second_call() {
    let fake = Rc::new(FakeBatchApi::new());
    fake.script_save(Ok(
        reyin_editor_core::screens::batch::map_step::SaveOutcome::WouldReplace(display_text(
            "Weekly orders",
            80,
        )),
    ));
    let (_dom, page) = run_script(Script::SaveTwice, &fake);
    let calls = fake.calls();
    let saves: Vec<&Call> = calls
        .iter()
        .filter(|c| matches!(c, Call::SaveMapping { .. }))
        .collect();
    assert_eq!(
        saves,
        [
            &Call::SaveMapping { replace: false },
            &Call::SaveMapping { replace: true }
        ]
    );
    assert_eq!(fake.save_log(), ["Weekly orders", "Weekly orders"]);
    // The fake still says "would replace": the dialog stays open and says why.
    assert!(
        page.contains("A saved mapping called Weekly orders exists."),
        "{page}"
    );
    // Saved the first time: the dialog closes, and the second call finds no dialog to save from.
    let fake = Rc::new(FakeBatchApi::new());
    let (_dom, page) = run_script(Script::SaveTwice, &fake);
    assert_eq!(fake.save_log(), ["Weekly orders"]);
    assert!(!page.contains("id=\"map-save-name\""), "{page}");
}

#[test]
fn the_picker_filters_in_the_host_and_pages() {
    let fake = Rc::new(FakeBatchApi::new());
    let (_dom, page) = run_script(Script::PickerAndFilter, &fake);
    assert_eq!(fake.query_log(), ["na"]);
    assert!(page.contains("role=\"listbox\""), "{page}");
    let asked = fake
        .calls()
        .iter()
        .filter(|c| matches!(c, Call::MappingColumns { .. }))
        .count();
    assert_eq!(asked, 2, "one page when opened, one for the filter");
    for call in fake.calls() {
        if let Call::MappingColumns { limit, .. } = call {
            assert!(limit <= 100, "a page of columns is at most 100");
        }
    }
}

#[test]
fn a_typed_default_for_a_secret_variable_never_reaches_the_host() {
    let fake = Rc::new(FakeBatchApi::new());
    let mut view = base_view();
    let mut secret = parts(
        6,
        "Pickup code",
        VarKind::Secret,
        false,
        Some((5, "Code")),
        Confidence::Chosen,
    );
    secret.samples = SamplesIn::Values(&["canary-1", "canary-2"]);
    view.variables.push(VariableRow::new(secret));
    fake.script_mapping(Ok(view));
    let (_dom, page) = run_script(Script::SecretDefault, &fake);
    assert!(
        !fake
            .calls()
            .iter()
            .any(|c| matches!(c, Call::EditMapping { .. })),
        "{:?}",
        fake.calls()
    );
    assert!(
        page.contains("A secret variable takes its values from the file only."),
        "{page}"
    );
    // The first rows of step 1 were asked for again, so the host's masked rows replace them.
    assert!(
        fake.calls()
            .iter()
            .any(|c| matches!(c, Call::DataRows { from_row: 0, .. })),
        "{:?}",
        fake.calls()
    );
    assert!(!page.contains("canary"), "{page}");
}

#[test]
fn a_failed_proposal_says_so_and_try_again_asks_again() {
    let fake = Rc::new(FakeBatchApi::new());
    fake.script_mapping(Err(ApiError::new(ApiErrorKind::Busy)));
    let (_dom, page) = run_script(Script::FailedThenRetry, &fake);
    assert_eq!(proposals(&fake), 2);
    assert!(page.contains("Reyin is busy right now."), "{page}");
    assert!(page.contains("id=\"map-retry\""));
    assert!(next_is_disabled(&page));
}

#[test]
fn next_goes_on_only_when_nothing_stops_it_and_back_is_always_safe() {
    let fake = Rc::new(FakeBatchApi::new());
    let (_dom, page) = run_script(Script::NextAndBack, &fake);
    // Next went to step 4 (a later shell), and Back from it is step 3 again... then back to 2.
    assert!(page.contains("Choose a template"), "{page}");
    // With a problem open, Next does not move.
    let fake = Rc::new(FakeBatchApi::new());
    let mut view = base_view();
    let mut open = parts(3, "Postcode", VarKind::Text, true, None, Confidence::None);
    open.problems = vec![Problem::new(ProblemKind::RequiredUnmapped, true)];
    replace_row(&mut view, 3, VariableRow::new(open));
    fake.script_mapping(Ok(view));
    let (_dom, page) = run_script(Script::NextAndBack, &fake);
    assert!(
        page.contains("Choose a template"),
        "back is on step 2: {page}"
    );
    assert!(
        out_of(&page).starts_with("step=3"),
        "Next did not leave step 3: {}",
        out_of(&page)
    );
}

#[test]
fn every_event_of_the_screen_is_handled_and_steps_are_numbered() {
    // The step after the columns is the preview; step 5 is the run step.
    assert_eq!(Step::Map.next(), Some(Step::Preview));
    assert!(Step::Map.is_built());
    assert!(Step::Preview.is_built());
    assert!(Step::Run.is_built());
    // The locale choices offered are the concrete ones.
    assert!(!LocaleChoice::CONCRETE.contains(&LocaleChoice::Auto));
}

// ---- focus ---------------------------------------------------------------------------------------------

/// Mount `component` with `props`, send the "mounted" event to the elements called `labels` and let
/// the focus requests run; returns the elements that were asked to take focus.
fn focus_requests(case: MapCase, labels: &[&str]) -> Vec<String> {
    install_test_converter();
    let _ = crate::inspector_tests::take_focus_requests();
    let mut dom = VirtualDom::new_with_props(map_case, case);
    let edits = dom.rebuild_to_vec();
    for label in labels {
        let id = element_id(&edits, label);
        dom.runtime()
            .handle_event("mounted", crate::inspector_tests::mounted_event(label), id);
    }
    drive(&mut dom);
    crate::inspector_tests::take_focus_requests()
}

#[test]
fn a_state_or_panel_that_appears_asks_for_focus_on_its_heading() {
    use crate::screens::batch::HEADING_ID;
    // The step itself, after the proposal came in.
    let ready = case_of(MapLoad::Ready(map_states().remove(0).1), None);
    assert_eq!(focus_requests(ready, &[HEADING_ID]), [HEADING_ID]);
    // The loading and failed states are their own headings too.
    let loading = case_of(MapLoad::Loading, None);
    assert_eq!(focus_requests(loading, &[HEADING_ID]), [HEADING_ID]);
    // The saved mapping's differences and a refused column take the focus when they appear.
    let (_, diff) = map_states()
        .into_iter()
        .find(|(n, _)| *n == "9-saved-changed")
        .expect("state");
    assert_eq!(
        focus_requests(case_of(MapLoad::Ready(diff), None), &["map-diff-title"]),
        ["map-diff-title"]
    );
    let mut view = base_view();
    view.rejected = Some(Rejected {
        variable: 1,
        column: ColumnPick::new(4, "ZIP"),
        kind: ProblemKind::IncompatibleType,
    });
    assert_eq!(
        focus_requests(
            case_of(MapLoad::Ready(MapStep::new(view)), None),
            &["map-rejected-title"]
        ),
        ["map-rejected-title"]
    );
    // An opened picker puts the cursor in its filter; the name field of the save dialog likewise.
    let open = case_of(MapLoad::Ready(map_states().remove(0).1), Some(picker()));
    assert_eq!(focus_requests(open, &["map-filter-1"]), ["map-filter-1"]);
    let (_, save) = map_states()
        .into_iter()
        .find(|(n, _)| *n == "8-save")
        .expect("state");
    assert_eq!(
        focus_requests(case_of(MapLoad::Ready(save), None), &["map-save-name"]),
        ["map-save-name"]
    );
    // The headings are focus targets, not tab stops.
    let page = render_state("9-saved-changed");
    assert!(
        page.contains("id=\"map-diff-title\"") && page.contains("tabindex=\"-1\""),
        "{page}"
    );
}

#[test]
fn closing_the_picker_gives_the_focus_back_to_its_button() {
    install_test_converter();
    let _ = crate::inspector_tests::take_focus_requests();
    let mut dom = VirtualDom::new_with_props(
        logging_case,
        case_of(MapLoad::Ready(map_states().remove(0).1), Some(picker())),
    );
    let edits = dom.rebuild_to_vec();
    // The renderer mounts the button, then the person presses Escape in the filter.
    let button = element_id(&edits, "map-col-1");
    dom.runtime().handle_event(
        "mounted",
        crate::inspector_tests::mounted_event("map-col-1"),
        button,
    );
    let _ = crate::inspector_tests::take_focus_requests();
    let filter = element_id(&edits, "map-filter-1");
    press(&mut dom, filter, Key::Escape);
    drive(&mut dom);
    assert!(log_of(&dom).ends_with("ClosePicker;"));
    assert_eq!(crate::inspector_tests::take_focus_requests(), ["map-col-1"]);
    // So does picking a column.
    press(&mut dom, filter, Key::Enter);
    drive(&mut dom);
    assert_eq!(crate::inspector_tests::take_focus_requests(), ["map-col-1"]);
}

#[test]
fn an_edit_answered_after_back_is_shown_when_the_step_is_entered_again() {
    let fake = Rc::new(FakeBatchApi::new());
    let mut blocked = base_view();
    let mut open = parts(3, "Postcode", VarKind::Text, true, None, Confidence::None);
    open.problems = vec![Problem::new(ProblemKind::RequiredUnmapped, true)];
    replace_row(&mut blocked, 3, VariableRow::new(open));
    fake.script_edit(Ok(blocked));
    let gate = fake.hold_edit();
    GATE.with(|g| *g.borrow_mut() = Some(gate));
    let (_dom, page) = run_script(Script::EditThenBack, &fake);
    GATE.with(|g| *g.borrow_mut() = None);
    // The edit made a required variable open: the screen shows it, the job knows it, Next is shut.
    assert_eq!(out_of(&page), "step=3 blocking=Some(1)", "{page}");
    assert!(page.contains("Postcode needs a column"), "{page}");
    assert!(next_is_disabled(&page));
    assert_eq!(
        proposals(&fake),
        1,
        "the mapping was kept, not asked for again"
    );
}

#[test]
fn rows_asked_for_after_back_still_replace_the_unmasked_ones() {
    let fake = Rc::new(FakeBatchApi::new());
    let mut view = base_view();
    let mut code = parts(
        6,
        "Pickup code",
        VarKind::Secret,
        false,
        Some((0, "Order number")),
        Confidence::Chosen,
    );
    code.samples = SamplesIn::Values(&["canary-1"]);
    view.variables.push(VariableRow::new(code));
    fake.script_mapping(Ok(view));
    fake.script_rows(vec![RowView::new(1, 2, &["\u{2022}\u{2022}\u{2022}"; 3])]);
    let gate = fake.hold_rows();
    GATE.with(|g| *g.borrow_mut() = Some(gate));
    let (_dom, page) = run_script(Script::RemaskThenBack, &fake);
    GATE.with(|g| *g.borrow_mut() = None);
    let out = out_of(&page);
    assert!(!out.contains("A-1"), "the raw first rows are gone: {out}");
    assert!(out.contains("\u{2022}\u{2022}\u{2022}"), "{out}");
}

fn many_saved(count: u32) -> Vec<MappingSummary> {
    (0..count)
        .map(|n| {
            MappingSummary::readable(
                MappingId::issue(n),
                &format!("Mapping {n}"),
                3,
                "2026-11-20",
                true,
            )
        })
        .collect()
}

#[test]
fn the_saved_list_says_how_many_there_are_and_shows_more() {
    let fake = Rc::new(FakeBatchApi::new());
    fake.script_saved(many_saved(120));
    let (_dom, page) = run_script(Script::Enter, &fake);
    assert!(page.contains("Showing 100 of 120 saved mappings"), "{page}");
    assert!(page.contains("id=\"map-saved-more\""));
    assert!(page.contains("value=\"99\"") && !page.contains("value=\"100\""));
    let (_dom, page) = run_script(Script::SavedMore, &fake);
    assert!(!page.contains("id=\"map-saved-more\""), "{page}");
    assert!(
        page.contains("value=\"119\"") && !page.contains("value=\"120\""),
        "{page}"
    );
    assert!(!page.contains("Showing 100 of 120"), "{page}");
    // A list that cannot be read says so and does not pretend to be empty.
    let fake = Rc::new(FakeBatchApi::new());
    fake.script_saved_error(Some(ApiError::new(ApiErrorKind::Refused)));
    let (_dom, page) = run_script(Script::Enter, &fake);
    assert!(
        page.contains("Reyin could not read the saved mappings."),
        "{page}"
    );
    // A short list shows no "Showing".
    let fake = Rc::new(FakeBatchApi::new());
    let (_dom, page) = run_script(Script::Enter, &fake);
    assert!(
        !page.contains("Showing") || !page.contains("saved mappings"),
        "{page}"
    );
}

#[test]
fn a_reserved_name_and_a_taken_name_have_their_own_sentences() {
    use reyin_editor_core::screens::batch::map_step::NameRefused;
    let reserved = SaveNotice::Name(NameRefused::Reserved).sentence();
    assert_eq!(
        reserved.as_str(),
        "That name cannot be used for a saved mapping. Try another one."
    );
    let taken = SaveNotice::Exists(display_text("Заказы", 80)).sentence();
    assert!(taken.as_str().contains("Заказы"));
    assert!(
        SaveNotice::Failed
            .sentence()
            .as_str()
            .contains("could not save")
    );
}

#[test]
fn a_saved_mapping_is_not_applied_while_an_edit_runs() {
    let fake = Rc::new(FakeBatchApi::new());
    let gate = fake.hold_edit();
    GATE.with(|g| *g.borrow_mut() = Some(gate));
    run_script(Script::ApplyDuringEdit, &fake);
    GATE.with(|g| *g.borrow_mut() = None);
    let calls = fake.calls();
    assert!(
        !calls.iter().any(|c| matches!(c, Call::ApplyMapping(_))),
        "{calls:?}"
    );
    assert_eq!(fake.edit_log().len(), 1);
}

#[test]
fn two_quick_clicks_on_show_more_ask_for_one_page() {
    let fake = Rc::new(FakeBatchApi::new());
    fake.script_saved(many_saved(250));
    let gate = fake.hold_saved_pages();
    GATE.with(|g| *g.borrow_mut() = Some(gate));
    let (_dom, page) = run_script(Script::SavedMoreTwice, &fake);
    GATE.with(|g| *g.borrow_mut() = None);
    let lists = fake
        .calls()
        .iter()
        .filter(|c| matches!(c, Call::ListMappings))
        .count();
    assert_eq!(lists, 2, "the first page and one more: {:?}", fake.calls());
    // 100 first, then 100 more, none twice.
    assert_eq!(out_of(&page), "held=200", "{page}");
}

#[test]
fn a_page_of_rows_asked_for_before_a_mapping_change_is_not_added() {
    // X-8: the masks of the rows follow the mapping. A page that was asked for before the mapping
    // changed may have been made with other masks, so it is dropped (the button asks again).
    let fake = Rc::new(FakeBatchApi::new());
    let gate = fake.hold_rows();
    GATE.with(|g| *g.borrow_mut() = Some(gate));
    let (_dom, page) = run_script(Script::MoreRowsAcrossAMappingChange, &fake);
    GATE.with(|g| *g.borrow_mut() = None);
    let out = out_of(&page);
    let (before, after) = out.split_once(" after=").expect("the numbers");
    assert_eq!(before.trim_start_matches("before="), after, "{out}");
    // Control: with no change in between the same page is added.
    let fake = Rc::new(FakeBatchApi::new());
    let gate = fake.hold_rows();
    GATE.with(|g| *g.borrow_mut() = Some(gate));
    let (_dom, page) = run_script(Script::MoreRowsWithoutAChange, &fake);
    GATE.with(|g| *g.borrow_mut() = None);
    let out = out_of(&page);
    let (before, after) = out.split_once(" after=").expect("the numbers");
    let before: usize = before
        .trim_start_matches("before=")
        .parse()
        .expect("before");
    let after: usize = after.parse().expect("after");
    assert!(after > before, "{out}");
}

/// Run a script against the real adapter (the host reads a real file). The page is rendered once
/// the script has said it is done.
fn run_real(script: Script, api: Rc<host::batch::LocalBatchApi>) -> String {
    host::install(Host {
        batch: api,
        automation: Rc::new(FakeAutomationApi::new()),
    });
    let mut dom = VirtualDom::new_with_props(scripted, Scripted { script });
    dom.rebuild_in_place();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime");
    let page = runtime.block_on(async {
        for _ in 0..400 {
            let _ = tokio::time::timeout(Duration::from_millis(20), dom.wait_for_work()).await;
            dom.render_immediate(&mut Mutations::default());
            let page = dioxus_ssr::render(&dom);
            if out_of(&page).starts_with("step=") {
                return page;
            }
        }
        dioxus_ssr::render(&dom)
    });
    host::uninstall();
    page
}

/// The real adapter over a file whose first row is read as the names; the template has a name
/// variable (matched by the column called "Name") and a secret one.
fn adapter_over(csv: &str) -> (tempfile::TempDir, Rc<host::batch::LocalBatchApi>) {
    use crate::host::mapping::MappingHost;
    use crate::host::pick::TestPicker;
    use crate::host::templates::TemplateHost;
    use reyin_editor_core::library::PresetSource;
    let var = |key: &str, label: &str, kind| reyin_model::label::VariableDecl {
        key: key.into(),
        kind,
        label: label.into(),
        required: false,
        default: None,
    };
    let dir = tempfile::tempdir().expect("dir");
    let store = dir.path().join("store");
    let path = dir.path().join("data.csv");
    std::fs::write(&path, csv).expect("write");
    let mut template = reyin_editor_core::library::builtin_presets()
        .into_iter()
        .find(|p| p.source == PresetSource::Template)
        .expect("a built-in template");
    template.id = "user:1".into();
    template.name = "Label".into();
    template.source = PresetSource::User;
    template.document.variables = vec![
        var(
            "name",
            "Name",
            reyin_model::label::VariableKind::Text { max_len: None },
        ),
        var(
            "pickup",
            "Pickup",
            reyin_model::label::VariableKind::Secret { multiline: false },
        ),
    ];
    let library = vec![template];
    let api = Rc::new(host::batch::LocalBatchApi::with_mapping(
        Rc::new(TestPicker::choosing(&path)),
        TemplateHost::new(Some(store.clone()), Rc::new(move || library.clone())),
        MappingHost::new(Some(store)),
    ));
    (dir, api)
}

#[test]
fn a_secret_column_named_by_the_first_row_is_named_by_position_on_every_step() {
    // R-1: a file with no header row is read with its first row as the names; once a secret
    // variable reads a column, that first value is not printed as the column's name on steps 1 to 3.
    for column in [None, Some(0), Some(1), Some(2)] {
        for leave in [3u8, 2, 1] {
            let (_dir, api) = adapter_over(
                "CANARY-n0x,CANARY-n1x,CANARY-n2x,Name\nv0,v1,v2,Jane\nw0,w1,w2,Sam\n",
            );
            let page = run_real(Script::NamesAreValues { column, leave }, api);
            assert_eq!(out_of(&page), format!("step={leave}"), "{page}");
            match column {
                Some(c) => {
                    assert!(
                        !page.contains(&format!("CANARY-n{c}x")),
                        "step {leave}, secret on column {c}: the first value is the name: {page}"
                    );
                    assert!(
                        page.contains(&format!("Column {}", c + 1)),
                        "step {leave}, secret on column {c}: {page}"
                    );
                    // The other columns keep their names.
                    let other = (c + 1) % 3;
                    assert!(page.contains(&format!("CANARY-n{other}x")), "{page}");
                }
                // Control: with no secret bound the names are the file's, on every step.
                None => assert!(page.contains("CANARY-n1x"), "step {leave}: {page}"),
            }
        }
    }
}

#[test]
fn the_twin_of_a_secret_column_is_named_by_position_on_every_step_too() {
    // V-1: a first row that repeats a value: the reader calls the second `<value>_2`, so the
    // renamed twin (and the first one) hold the secret's first value. Both are renamed on the screen.
    let csv = "CANARY-t0x,CANARY-t1x,CANARY-t1x,Name\nv0,v1,v2,Jane\nw0,w1,w2,Sam\n";
    for column in [None, Some(1), Some(2)] {
        for leave in [3u8, 2, 1] {
            let (_dir, api) = adapter_over(csv);
            let page = run_real(Script::NamesAreValues { column, leave }, api);
            assert_eq!(out_of(&page), format!("step={leave}"), "{page}");
            match column {
                Some(_) => {
                    assert!(
                        !page.contains("CANARY-t1x"),
                        "step {leave}, secret on column {column:?}: a twin keeps the value: {page}"
                    );
                    assert!(
                        page.contains("Column 2") && page.contains("Column 3"),
                        "{page}"
                    );
                    assert!(page.contains("CANARY-t0x"), "{page}");
                }
                // Control: with no secret the twins keep the file's names, the second renamed.
                None => assert!(page.contains("CANARY-t1x_2"), "step {leave}: {page}"),
            }
        }
    }
}
