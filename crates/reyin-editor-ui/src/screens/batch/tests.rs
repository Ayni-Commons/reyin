//! Tests of steps 1 and 2 of the batch job: one state test and one golden HTML for every state of
//! mockups P-19 and P-20 this build can reach, the XSS corpus through every text field (also end to
//! end through the real adapter on a hostile file), the keyboard paths, and the workspace driven
//! against the fake API.
//!
//! Goldens are regenerated with `REYIN_BLESS=1 cargo test -p reyin-editor-ui --features native-api
//! screens::batch`. The DOM does not differ between light and dark (tokens do), so one golden per
//! state is the whole picture; there are no pixel snapshots.

use super::data_step::{DataEvent, DataStepView};
use super::stepper::{Ctx, WorkspaceBody};
use super::template_step::{TemplateEvent, TemplateLoad, TemplateStepView};
use crate::corpus_harness::assert_corpus_inert;
use crate::host::{self, Host};
use crate::inspector_tests::{element_id, install_test_converter, key_event};
use crate::screens::state::DroppedFile;
use crate::screens::tests::golden;
use dioxus::dioxus_core::Mutations;
use dioxus::prelude::*;
use reyin_editor_core::screens::batch::data_step::{
    DataNote, DataParts, DataState, DataSummary, DelimiterChoice, EncodingChoice, Failure,
    FormatChoice, HeaderChoice, HeaderWhy, NoteKind, ReadChoices, RowView, Unsure,
};
use reyin_editor_core::screens::batch::job::BatchJob;
use reyin_editor_core::screens::batch::template_step::{
    MatchParts, PresetShape, PresetView, TemplateMatchView, TemplateOrigin, TemplateRanking,
    TemplateStep,
};
use reyin_editor_core::screens::corpus::XSS_CORPUS;
use reyin_editor_core::screens::fakes::{Call, FakeAutomationApi, FakeBatchApi};
use reyin_editor_core::screens::{
    ApiError, ApiErrorKind, DisplayText, FileHandle, TableHandle, display_text,
};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

// ---- data -------------------------------------------------------------------------------------

fn parts<'a>(
    name: &'a str,
    columns: Vec<&'a str>,
    rows: Vec<RowView>,
    count: u64,
) -> DataParts<'a> {
    DataParts {
        table: TableHandle::issue(1),
        file_name: name,
        format: FormatChoice::Csv,
        encoding: Some("utf-8"),
        delimiter: None,
        unsure: None,
        header: HeaderChoice::Present,
        header_why: HeaderWhy::Default,
        header_needs_confirmation: false,
        rows: count,
        columns,
        size_bytes: 40 * 1024 * 1024,
        notes: Vec::new(),
        first_rows: rows,
    }
}

fn sample_rows() -> Vec<RowView> {
    vec![
        RowView::new(1, 2, &["A-10242", "Alex Sample", "3 Sample Street", "3"]),
        RowView::new(2, 3, &["A-10243", "Riley Testcase", "4 Sample Street", "1"]),
        RowView::new(7, 9, &["A-10247", "Taylor Sample", "8 Sample Street", "2"]),
    ]
}

const COLUMNS: [&str; 4] = ["Order number", "Name", "Address", "Qty"];

fn summary_with(edit: impl FnOnce(&mut DataParts<'_>)) -> DataSummary {
    let mut p = parts("orders-week-46.csv", COLUMNS.to_vec(), sample_rows(), 142);
    edit(&mut p);
    DataSummary::from_parts(p)
}

fn loaded(
    summary: DataSummary,
    changed: bool,
    confirm_header: bool,
    confirm_reading: bool,
) -> DataState {
    let mut job = BatchJob::default();
    job.set_loaded(FileHandle::issue(1), &summary);
    if confirm_header {
        job.confirm_header();
    }
    if confirm_reading {
        job.confirm_reading();
    }
    DataState::loaded(summary, &job, changed)
}

fn failure(name: &str, code: &'static str, kind: ApiErrorKind) -> DataState {
    let mut error = ApiError::new(kind);
    error.code = Some(code);
    DataState::Failed(Failure::from_error(&display_text(name, 80), &error))
}

/// Every built state of P-19, by a name for its golden. 17 (odd text) is the hostile variant.
fn data_states() -> Vec<(&'static str, DataState)> {
    let formats = vec![
        FormatChoice::Csv,
        FormatChoice::Tsv,
        FormatChoice::Json,
        FormatChoice::Ndjson,
    ];
    let large = summary_with(|p| {
        p.rows = 12_480;
        p.first_rows = sample_rows();
    });
    let encoding = summary_with(|p| {
        p.file_name = "clientes.csv";
        p.unsure = Some(Unsure::Encoding);
        p.rows = 63;
    });
    let separator = summary_with(|p| {
        p.file_name = "one-column.csv";
        p.unsure = Some(Unsure::Separator);
        p.columns = vec!["a;b;c"];
        p.rows = 63;
    });
    let header = summary_with(|p| {
        p.header_why = HeaderWhy::Detected;
        p.header_needs_confirmation = true;
    });
    let notes = summary_with(|p| {
        p.notes = vec![
            DataNote {
                kind: NoteKind::RowsOffShape,
                count: 3,
                rows: vec![31, 77, 90],
            },
            DataNote {
                kind: NoteKind::BlankRowsDropped,
                count: 6,
                rows: vec![],
            },
            DataNote {
                kind: NoteKind::UnusualCharacters,
                count: 2,
                rows: vec![],
            },
        ];
    });
    let hostile = XSS_CORPUS[0];
    let odd = summary_with(|p| {
        p.file_name = hostile;
        p.columns = vec![
            hostile,
            "=HYPERLINK(\"http://bad.example\")",
            "Qty",
            "__proto__",
        ];
        p.first_rows = vec![RowView::new(
            2,
            3,
            &[hostile, "Robin \"Drop\" & Co", "=cmd|' /C calc'!A0", "1"],
        )];
        p.rows = 142;
    });
    vec![
        (
            "data-1-empty",
            DataState::Empty {
                formats: formats.clone(),
            },
        ),
        (
            "data-1-dropped",
            DataState::Dropped {
                name: display_text("orders-week-46.csv", 80),
            },
        ),
        ("data-2-dragging", DataState::Dragging),
        (
            "data-3-reading",
            DataState::Reading {
                name: display_text("orders-q4-2026.csv", 80),
                size_bytes: Some(38 << 20),
            },
        ),
        (
            "data-4-loaded",
            loaded(summary_with(|_| {}), false, false, false),
        ),
        ("data-5-large", loaded(large, false, false, false)),
        (
            "data-7-encoding-unsure",
            loaded(encoding, false, false, false),
        ),
        (
            "data-7-separator-unsure",
            loaded(separator, false, false, false),
        ),
        ("data-8-header-found", loaded(header, false, false, false)),
        ("data-9-notes", loaded(notes, false, false, false)),
        (
            "data-10-cannot-read",
            failure(
                "orders-week-46.csv",
                "E-CSV-UNTERMINATED",
                ApiErrorKind::Refused,
            ),
        ),
        (
            "data-11-over-limit",
            failure("orders-q4-2026.csv", "E-LIMIT-ROWS", ApiErrorKind::Limit),
        ),
        (
            "data-13-old-format",
            failure(
                "orders-2019.xls",
                "E-UNSUPPORTED",
                ApiErrorKind::Unavailable,
            ),
        ),
        (
            "data-13-workbook",
            failure("orders.xlsx", "E-UNSUPPORTED", ApiErrorKind::Unavailable),
        ),
        (
            "data-14-empty-file",
            loaded(summary_with(|p| p.rows = 0), false, false, false),
        ),
        (
            "data-16-changed",
            loaded(summary_with(|_| {}), true, false, false),
        ),
        ("data-17-odd-text", loaded(odd, false, false, false)),
    ]
}

#[derive(Props, Clone, PartialEq)]
struct DataCase {
    state: DataState,
    choices: ReadChoices,
}

fn data_case(case: DataCase) -> Element {
    rsx! { DataStepView { state: case.state, choices: case.choices, on_event: |_| {} } }
}

/// A view that writes the events it gets into the page, for the keyboard tests.
fn logging_data_case(case: DataCase) -> Element {
    let mut log = use_signal(String::new);
    rsx! {
        DataStepView {
            state: case.state,
            choices: case.choices,
            on_event: move |event: DataEvent| log.write().push_str(&format!("{event:?};")),
        }
        span { id: "log", "{log}" }
    }
}

fn render_data(state: DataState, choices: ReadChoices) -> String {
    let mut dom = VirtualDom::new_with_props(data_case, DataCase { state, choices });
    dom.rebuild_in_place();
    dioxus_ssr::render(&dom)
}

fn escaped(text: &str) -> String {
    text.replace('&', "&#38;")
        .replace('<', "&#60;")
        .replace('>', "&#62;")
        .replace('"', "&#34;")
        .replace('\'', "&#39;")
}

#[test]
fn each_built_data_state_shows_what_the_mockup_says() {
    let states = data_states();
    let find = |name: &str| {
        states
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, s)| s.clone())
            .unwrap_or_else(|| panic!("no state {name}"))
    };
    let html = |name: &str| render_data(find(name), ReadChoices::default());
    // 1: empty. The limits are stated, only readable formats are listed, nothing else is offered.
    let page = html("data-1-empty");
    assert!(
        page.contains("Pick your data file") && page.contains("Choose a file"),
        "{page}"
    );
    assert!(
        page.contains("100,000 rows, 512 columns and 64 MB"),
        "{page}"
    );
    assert!(
        page.contains("JSON lines") && !page.contains("Excel workbooks (.xlsx)"),
        "{page}"
    );
    assert!(
        page.contains("Choose a file to continue") && page.contains("disabled=true"),
        "{page}"
    );
    // The dropped file offers the dialog; it does not read.
    let page = html("data-1-dropped");
    assert!(
        page.contains("Choose the file you dropped")
            && page.contains("nothing is read until you do"),
        "{page}"
    );
    // 2 dragging, 3 reading (no progress figure, a Cancel).
    assert!(html("data-2-dragging").contains("Release to choose the file"));
    let page = html("data-3-reading");
    assert!(
        page.contains("Reading your file") && page.contains("38 MB of 64 MB allowed"),
        "{page}"
    );
    assert!(
        page.contains("id=\"data-cancel\"") && !page.contains("rows so far"),
        "{page}"
    );
    // 4 loaded: counts, the first rows with row and line, and the settings.
    let page = html("data-4-loaded");
    assert!(
        page.contains("142 rows") && page.contains("4 columns") && page.contains("CSV"),
        "{page}"
    );
    assert!(
        page.contains("(line 9)") && page.contains("Show more rows"),
        "{page}"
    );
    assert!(
        page.contains("How we read this file") && page.contains("Column names are in row 1"),
        "{page}"
    );
    assert!(
        page.contains("Continue to templates") && !page.contains("disabled=true"),
        "{page}"
    );
    // 5 large: rows come as asked.
    assert!(html("data-5-large").contains("large file"));
    // 7 unsure: a banner, the choices, and Next waits until the person has looked.
    let page = html("data-7-encoding-unsure");
    assert!(
        page.contains("different text encoding") && page.contains("This looks right"),
        "{page}"
    );
    assert!(
        page.contains("Check the sample first") && page.contains("disabled=true"),
        "{page}"
    );
    assert!(html("data-7-separator-unsure").contains("another separator"));
    // 8 header found: confirm it to go on.
    let page = html("data-8-header-found");
    assert!(
        page.contains("Check that this is right") && page.contains("Use this"),
        "{page}"
    );
    assert!(
        page.contains("Confirm the column names to continue"),
        "{page}"
    );
    // 9 notes in plain words, with row numbers.
    let page = html("data-9-notes");
    assert!(page.contains("Things to know about this file"), "{page}");
    assert!(
        page.contains("(rows 31, 77, 90)") && page.contains("6 blank rows were dropped"),
        "{page}"
    );
    // 10, 11, 13, 14: heading, sentence, why, what to do, Details (the code only there).
    let page = html("data-10-cannot-read");
    assert!(
        page.contains("We could not read this file") && page.contains("What to do: "),
        "{page}"
    );
    assert!(
        page.contains("read: E-CSV-UNTERMINATED") && page.contains("Details"),
        "{page}"
    );
    let sentence = page.split("batch-banner-text").nth(1).unwrap_or_default();
    assert!(
        !sentence
            .split('<')
            .next()
            .unwrap_or_default()
            .contains("E-CSV"),
        "{page}"
    );
    let page = html("data-11-over-limit");
    assert!(
        page.contains("This file is too big") && page.contains("The limit is 100,000 rows."),
        "{page}"
    );
    assert!(html("data-13-old-format").contains("This file type is too old"));
    let page = html("data-13-workbook");
    assert!(
        page.contains("This file type is not supported here") && page.contains("Save As"),
        "{page}"
    );
    let page = html("data-14-empty-file");
    assert!(
        page.contains("This file is empty") && page.contains("has no rows"),
        "{page}"
    );
    // 16 changed on disk: reload or keep.
    let page = html("data-16-changed");
    assert!(
        page.contains("changed on your computer")
            && page.contains("Reload the file")
            && page.contains("Keep what I have"),
        "{page}"
    );
    assert!(
        page.contains("Reload the file to continue") && page.contains("disabled=true"),
        "{page}"
    );
    // 17 odd text: shown as text, escaped, never as markup.
    let page = html("data-17-odd-text");
    assert!(
        page.contains("&#60;img src=x onerror=alert(1)&#62;"),
        "{page}"
    );
    assert!(
        !page.contains("<img") && !page.contains("<script"),
        "{page}"
    );
    assert!(
        page.contains("=cmd|&#39; /C calc&#39;!A0"),
        "formulas are text: {page}"
    );
    // The built states are exactly the numbers the view-model says it builds.
    let mut numbers: Vec<u8> = states.iter().map(|(_, s)| s.p19_state()).collect();
    numbers.push(17);
    numbers.sort_unstable();
    numbers.dedup();
    let mut built = reyin_editor_core::screens::batch::data_step::BUILT.to_vec();
    built.sort_unstable();
    assert_eq!(numbers, built);
}

#[test]
fn the_settings_show_the_choices_made_and_only_what_the_format_has() {
    let summary = summary_with(|_| {});
    let state = loaded(summary, false, false, false);
    let choices = ReadChoices {
        format: Some(FormatChoice::Csv),
        encoding: Some(EncodingChoice::Windows1252),
        delimiter: Some(DelimiterChoice::Semicolon),
        header: HeaderChoice::Auto,
    };
    let page = render_data(state, choices);
    for id in [
        "data-format",
        "data-encoding",
        "data-separator",
        "data-header",
    ] {
        assert!(page.contains(&format!("id=\"{id}\"")), "{id}: {page}");
    }
    // One option is selected in each list, the one chosen.
    assert!(page.contains("selected=true"), "{page}");
    for label in ["Windows-1252", "Semicolon", "Find the column names for me"] {
        assert!(page.contains(label), "{label}");
    }
    // JSON has no encoding or separator to choose.
    let json = summary_with(|p| p.format = FormatChoice::Json);
    let page = render_data(loaded(json, false, false, false), ReadChoices::default());
    assert!(
        page.contains("id=\"data-format\"") && !page.contains("id=\"data-encoding\""),
        "{page}"
    );
}

#[test]
fn wide_files_show_the_first_columns_and_count_the_rest() {
    let names: Vec<String> = (0..40).map(|n| format!("c{n}")).collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let cells = vec!["x"; 40];
    let summary =
        DataSummary::from_parts(parts("w.csv", refs, vec![RowView::new(1, 2, &cells)], 1));
    let page = render_data(loaded(summary, false, false, false), ReadChoices::default());
    assert!(
        page.contains("Showing the first 12 of 40 columns."),
        "{page}"
    );
    assert_eq!(page.matches("<td").count(), 12);
}

#[test]
fn golden_batch_data_states() {
    for (name, state) in data_states() {
        golden(name, &render_data(state, ReadChoices::default()));
    }
}

// ---- templates ---------------------------------------------------------------------------------

fn card(index: usize, title: &str, score: u16, preset: Option<PresetView>) -> TemplateMatchView {
    TemplateMatchView::new(
        index,
        MatchParts {
            title,
            origin: if index.is_multiple_of(2) {
                TemplateOrigin::Yours
            } else {
                TemplateOrigin::BuiltIn
            },
            size: "100 \u{d7} 60 mm",
            score,
            ambiguous: false,
            variables_total: 7,
            found: if score >= 900 { 7 } else { 4 },
            missing: if score >= 900 {
                vec![]
            } else {
                vec!["Gift note"]
            },
            unused_columns: if score >= 900 { 1 } else { 0 },
            preset,
        },
    )
}

fn step_of(scores: &[(&str, u16)], preset: Option<PresetView>) -> TemplateStep {
    let matches = scores
        .iter()
        .enumerate()
        .map(|(i, (title, score))| {
            card(i, title, *score, if i == 0 { preset.clone() } else { None })
        })
        .collect::<Vec<_>>();
    let total = u32::try_from(matches.len()).unwrap_or(0);
    TemplateStep::new(TemplateRanking::new(matches, total.max(1), 0))
}

fn template_states() -> Vec<(&'static str, TemplateLoad)> {
    let same = PresetView::new("Weekly orders", PresetShape::SameColumns, Some(4), 4);
    let other = PresetView::new("Weekly orders", PresetShape::Different, Some(8), 9);
    let hostile = XSS_CORPUS[0];
    vec![
        ("template-ranking", TemplateLoad::Ranking),
        (
            "template-1-strong",
            TemplateLoad::Ready(step_of(
                &[
                    ("Shipping label", 960),
                    ("Address label, small", 520),
                    ("Gift tag", 310),
                ],
                None,
            )),
        ),
        (
            "template-2-close",
            TemplateLoad::Ready(step_of(
                &[
                    ("Shipping label, 100 x 60", 880),
                    ("Shipping label, 100 x 150", 860),
                    ("Parcel label", 840),
                ],
                None,
            )),
        ),
        (
            "template-3-none",
            TemplateLoad::Ready(TemplateStep::new(TemplateRanking::new(vec![], 12, 0))),
        ),
        (
            "template-4-saved-recognised",
            TemplateLoad::Ready(step_of(
                &[("Shipping label", 960), ("Gift tag", 300)],
                Some(same),
            )),
        ),
        (
            "template-5-saved-other-shape",
            TemplateLoad::Ready(step_of(&[("Shipping label", 960)], Some(other))),
        ),
        (
            "template-6-no-templates",
            TemplateLoad::Ready(TemplateStep::new(TemplateRanking::new(vec![], 0, 0))),
        ),
        (
            "template-8-odd-names",
            TemplateLoad::Ready(step_of(
                &[(hostile, 830), ("Shipping label", 820)],
                Some(PresetView::new(
                    hostile,
                    PresetShape::SameColumns,
                    Some(4),
                    4,
                )),
            )),
        ),
        (
            "template-failed",
            TemplateLoad::Failed(ApiError::new(ApiErrorKind::Limit)),
        ),
    ]
}

#[derive(Props, Clone, PartialEq)]
struct TemplateCase {
    file: DataSummary,
    load: TemplateLoad,
}

fn template_case(case: TemplateCase) -> Element {
    rsx! { TemplateStepView { file: case.file, load: case.load, on_event: |_| {} } }
}

fn logging_template_case(case: TemplateCase) -> Element {
    let mut log = use_signal(String::new);
    rsx! {
        TemplateStepView {
            file: case.file,
            load: case.load,
            on_event: move |event: TemplateEvent| log.write().push_str(&format!("{event:?};")),
        }
        span { id: "log", "{log}" }
    }
}

fn render_template(load: TemplateLoad) -> String {
    let mut dom = VirtualDom::new_with_props(
        template_case,
        TemplateCase {
            file: summary_with(|_| {}),
            load,
        },
    );
    dom.rebuild_in_place();
    dioxus_ssr::render(&dom)
}

#[test]
fn each_built_template_state_shows_what_the_mockup_says() {
    let states = template_states();
    let html = |name: &str| {
        let load = states
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, l)| l.clone())
            .unwrap_or_else(|| panic!("no state {name}"));
        render_template(load)
    };
    // The file line is always there, with the change-file button.
    let page = html("template-1-strong");
    assert!(
        page.contains("orders-week-46.csv") && page.contains("Change file"),
        "{page}"
    );
    // 1: the strong match is selected for the person, with its numbers.
    assert!(
        page.contains("96% fit") && page.contains("7 of 7 variables have a column"),
        "{page}"
    );
    assert!(
        page.contains("aria-selected=\"true\"") && page.contains("Selected"),
        "{page}"
    );
    assert!(page.contains("Every variable has a column."), "{page}");
    assert!(
        page.contains("Continue to columns") && !page.contains("Why nothing is picked"),
        "{page}"
    );
    // 2: close matches select nothing, say why, and Next waits.
    let page = html("template-2-close");
    assert!(
        page.contains("Why nothing is picked") && page.contains("never guess"),
        "{page}"
    );
    assert!(!page.contains("aria-selected=\"true\""), "{page}");
    assert!(
        page.contains("Pick a template to continue") && page.contains("disabled=true"),
        "{page}"
    );
    // 3: none fits, 6: none exist; no "create from this file" button (deferred).
    let page = html("template-3-none");
    assert!(
        page.contains("No template fits") && !page.contains("Create from this file"),
        "{page}"
    );
    assert!(page.contains("No template to continue with"), "{page}");
    let page = html("template-6-no-templates");
    assert!(
        page.contains("You have no templates yet") && !page.contains("Create from this file"),
        "{page}"
    );
    // 4: the saved mapping that recognises the file, nothing applied by itself.
    let page = html("template-4-saved-recognised");
    assert!(
        page.contains("We know this file. It has the same 4 columns"),
        "{page}"
    );
    assert!(
        page.contains("Use the saved mapping") && page.contains("Choose a template myself"),
        "{page}"
    );
    assert!(
        page.contains("aria-pressed=\"false\"") && page.contains("Nothing is applied"),
        "{page}"
    );
    // 5: the difference in one sentence.
    let page = html("template-5-saved-other-shape");
    assert!(
        page.contains("expects 8 columns. This file has 9."),
        "{page}"
    );
    assert!(!page.contains("Use the saved mapping"), "{page}");
    // 8: names are text.
    let page = html("template-8-odd-names");
    assert!(
        page.contains("&#60;img src=x onerror=alert(1)&#62;") && !page.contains("<img"),
        "{page}"
    );
    // Ranking and failure.
    assert!(html("template-ranking").contains("Looking at your templates"));
    let page = html("template-failed");
    assert!(
        page.contains(&escaped(ApiErrorKind::Limit.sentence())),
        "{page}"
    );
    // The numbers of the built states are the view-model's.
    let mut numbers: Vec<u8> = states
        .iter()
        .filter_map(|(_, l)| match l {
            TemplateLoad::Ready(step) => Some(step.state().p20_state()),
            _ => None,
        })
        .collect();
    numbers.push(8);
    numbers.sort_unstable();
    numbers.dedup();
    let mut built = reyin_editor_core::screens::batch::template_step::BUILT.to_vec();
    built.sort_unstable();
    assert_eq!(numbers, built);
}

#[test]
fn golden_batch_template_states() {
    for (name, load) in template_states() {
        golden(name, &render_template(load));
    }
}

// ---- the corpus --------------------------------------------------------------------------------

#[test]
fn data_text_fields_are_inert_for_the_corpus() {
    // The file name in every state that shows it.
    for (label, make) in [
        (
            "DataState.Dropped (dropped name)",
            (|t: DisplayText| DataState::Dropped { name: t }) as fn(DisplayText) -> DataState,
        ),
        (
            "DataState.Reading (reading name; PickedFile.name flows into it)",
            |t| DataState::Reading {
                name: t,
                size_bytes: Some(1),
            },
        ),
    ] {
        // `label` says which state; the registry reads the literal.
        let _ = label;
        assert_corpus_inert(
            "DataState.Dropped, DataState.Reading, PickedFile.name (the file name)",
            |text| {
                VirtualDom::new_with_props(
                    data_case,
                    DataCase {
                        state: make(text),
                        choices: ReadChoices::default(),
                    },
                )
            },
        );
    }
    // The file name, a column name, a cell and the odd text of a failure message, in a loaded file.
    for (label, kind) in [
        (
            "DataSummary.file_name, DataSummary.encoding (file name, DataParts.file_name, DataParts.encoding)",
            0,
        ),
        ("DataSummary.columns (column name)", 1),
        ("RowView.cells (cell)", 2),
        ("DataSummary.columns and RowView.cells (column and cell)", 3),
    ] {
        for notes in [false, true] {
            let _ = label;
            assert_corpus_inert(
                "DataSummary.file_name, DataSummary.encoding, DataSummary.columns, RowView.cells, DataParts.file_name, DataParts.encoding (file name, encoding, column name, cell)",
                |text| {
                    let t = text.as_str();
                    let summary = DataSummary::from_parts(DataParts {
                        encoding: if kind == 0 { Some(t) } else { Some("utf-8") },
                        notes: if notes {
                            vec![DataNote {
                                kind: NoteKind::RowsOffShape,
                                count: 1,
                                rows: vec![3],
                            }]
                        } else {
                            vec![]
                        },
                        ..parts(
                            if kind == 0 { t } else { "f.csv" },
                            if kind == 1 || kind == 3 {
                                vec![t, t]
                            } else {
                                vec!["a", "b"]
                            },
                            vec![RowView::new(
                                1,
                                2,
                                &if kind >= 2 { [t, t] } else { ["x", "y"] },
                            )],
                            10,
                        )
                    });
                    VirtualDom::new_with_props(
                        data_case,
                        DataCase {
                            state: loaded(summary, false, false, false),
                            choices: ReadChoices::default(),
                        },
                    )
                },
            );
        }
    }
    // The name in a failure sentence, for every kind of failure.
    for code in ["E-CSV-UNTERMINATED", "E-LIMIT-ROWS", "E-UNSUPPORTED"] {
        assert_corpus_inert("Failure.file_name (failure file name)", |text| {
            VirtualDom::new_with_props(
                data_case,
                DataCase {
                    state: failure(text.as_str(), code, ApiErrorKind::Refused),
                    choices: ReadChoices::default(),
                },
            )
        });
    }
    assert_corpus_inert("empty file name", |text| {
        let summary = summary_with(|p| p.rows = 0);
        let name = text.as_str().to_owned();
        let mut state = loaded(summary, false, false, false);
        if let DataState::Failed(_) = &state {
            state = DataState::Failed(Failure::empty(&display_text(&name, 80)));
        }
        VirtualDom::new_with_props(
            data_case,
            DataCase {
                state,
                choices: ReadChoices::default(),
            },
        )
    });
}

#[test]
fn template_text_fields_are_inert_for_the_corpus() {
    let mount = |make: fn(&str) -> TemplateLoad| {
        move |text: DisplayText| {
            VirtualDom::new_with_props(
                template_case,
                TemplateCase {
                    file: summary_with(|_| {}),
                    load: make(text.as_str()),
                },
            )
        }
    };
    assert_corpus_inert(
        "TemplateMatchView.title, MatchParts.title (template title)",
        mount(|t| TemplateLoad::Ready(step_of(&[(t, 960), ("Other", 400)], None))),
    );
    assert_corpus_inert(
        "template title in a close list",
        mount(|t| TemplateLoad::Ready(step_of(&[(t, 880), (t, 870)], None))),
    );
    assert_corpus_inert(
        "PresetView.name (saved mapping name, recognised)",
        mount(|t| {
            TemplateLoad::Ready(step_of(
                &[("Label", 960)],
                Some(PresetView::new(t, PresetShape::SameColumns, Some(4), 4)),
            ))
        }),
    );
    assert_corpus_inert(
        "saved mapping name (other shape)",
        mount(|t| {
            TemplateLoad::Ready(step_of(
                &[("Label", 960)],
                Some(PresetView::new(t, PresetShape::Different, Some(8), 9)),
            ))
        }),
    );
    // The file line of step 2: the file name and the column names.
    assert_corpus_inert("step 2 file name and columns", |text| {
        let t = text.as_str();
        let summary = DataSummary::from_parts(parts(t, vec![t, t, t], sample_rows(), 3));
        VirtualDom::new_with_props(
            template_case,
            TemplateCase {
                file: summary,
                load: TemplateLoad::Ranking,
            },
        )
    });
    // Variable names that are missing (the card names them).
    assert_corpus_inert(
        "TemplateMatchView.missing, MatchParts.missing (missing variable name)",
        |text| {
            let matches = vec![TemplateMatchView::new(
                0,
                MatchParts {
                    title: "Label",
                    origin: TemplateOrigin::Yours,
                    size: "10 mm",
                    score: 700,
                    ambiguous: false,
                    variables_total: 3,
                    found: 1,
                    missing: vec![text.as_str(), text.as_str()],
                    unused_columns: 0,
                    preset: None,
                },
            )];
            VirtualDom::new_with_props(
                template_case,
                TemplateCase {
                    file: summary_with(|_| {}),
                    load: TemplateLoad::Ready(TemplateStep::new(TemplateRanking::new(
                        matches, 1, 0,
                    ))),
                },
            )
        },
    );
    // The card's size line, as the host words it.
    assert_corpus_inert(
        "TemplateMatchView.size, MatchParts.size (size line)",
        |text| {
            let matches = vec![TemplateMatchView::new(
                0,
                MatchParts {
                    title: "Label",
                    origin: TemplateOrigin::Yours,
                    size: text.as_str(),
                    score: 700,
                    ambiguous: false,
                    variables_total: 3,
                    found: 3,
                    missing: vec![],
                    unused_columns: 0,
                    preset: None,
                },
            )];
            VirtualDom::new_with_props(
                template_case,
                TemplateCase {
                    file: summary_with(|_| {}),
                    load: TemplateLoad::Ready(TemplateStep::new(TemplateRanking::new(
                        matches, 1, 0,
                    ))),
                },
            )
        },
    );
}

/// Run a virtual dom until it has nothing left to do (effects, spawned tasks).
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

#[test]
fn hostile_file_through_the_real_adapter_is_inert() {
    use crate::host::pick::TestPicker;
    use crate::host::templates::TemplateHost;
    use reyin_editor_core::library::PresetSource;
    use reyin_editor_core::screens::BatchApi as _;
    use std::cell::Cell;
    use std::future::Future;

    fn run<F: Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime")
            .block_on(future)
    }
    /// A CSV field: always quoted, so line breaks and quotes in the text stay in one cell.
    fn field(text: &str) -> String {
        format!("\"{}\"", text.replace('"', "\"\""))
    }

    let dir = tempfile::tempdir().expect("dir");
    let next = Cell::new(0usize);
    assert_corpus_inert("hostile csv and templates via the real adapter", |_| {
        // The harness asks for one mount per corpus string, in order: feed the raw string.
        let original = XSS_CORPUS[next.get()];
        next.set(next.get() + 1);
        if original.contains('\0') {
            // A NUL byte is not text: the reader refuses the file with its own code.
            let nul_path = dir.path().join("nul-byte.csv");
            std::fs::write(&nul_path, format!("a,b\n{},2\n", field(original))).expect("write");
            let api = host::batch::LocalBatchApi::with(
                Rc::new(TestPicker::choosing(&nul_path)),
                TemplateHost::new(None, Rc::new(Vec::new)),
            );
            let picked = run(api.pick_file(None)).expect("pick").expect("a file");
            let error = run(api.read_data(picked.handle, ReadChoices::default())).expect_err("NUL");
            assert_eq!(error.code, Some("E-NUL"));
        }
        let path = dir.path().join("hostile.csv");
        // The text is the header of one column, a cell of every row, a 4,096 character cell and
        // the formula and the script-object names the corpus carries.
        let long = "Z".repeat(4096);
        // The rest of the text goes through the adapter.
        let csv_text = original.replace('\0', "");
        let raw = csv_text.as_str();
        let csv = format!(
            "{},{},{}\n{},{},{}\n{},{},{}\n",
            field(raw),
            field("__proto__"),
            field("Long"),
            field(raw),
            field("=cmd|' /C calc'!A0"),
            field(&long),
            field("x"),
            field(raw),
            field("y"),
        );
        std::fs::write(&path, csv).expect("write");
        // A template whose title and variable names are the text, and a saved mapping.
        let mut template = reyin_editor_core::library::builtin_presets()
            .into_iter()
            .find(|p| p.source == PresetSource::Template)
            .expect("a built-in template");
        template.id = "user:1".into();
        template.name = raw.to_owned();
        template.source = PresetSource::User;
        template.document.variables = vec![
            reyin_model::label::VariableDecl {
                key: "a".into(),
                kind: reyin_model::label::VariableKind::Text { max_len: None },
                label: raw.to_owned(),
                required: true,
                default: None,
            },
            reyin_model::label::VariableDecl {
                key: "b".into(),
                kind: reyin_model::label::VariableKind::Text { max_len: None },
                label: raw.to_owned(),
                required: true,
                default: None,
            },
        ];
        let library = vec![template];
        let api = host::batch::LocalBatchApi::with(
            Rc::new(TestPicker::choosing(&path)),
            TemplateHost::new(None, Rc::new(move || library.clone())),
        );
        let picked = run(api.pick_file(None)).expect("pick").expect("a file");
        let summary = run(api.read_data(picked.handle, ReadChoices::default()))
            .unwrap_or_else(|e| panic!("corpus #{}: {e:?}", next.get() - 1));
        let ranking = run(api.rank_templates(summary.table)).expect("ranking");
        let state = loaded(summary.clone(), false, false, false);
        VirtualDom::new_with_props(
            both,
            Both {
                state,
                file: summary,
                load: TemplateLoad::Ready(TemplateStep::new(ranking)),
            },
        )
    });
    assert_eq!(
        next.get(),
        XSS_CORPUS.len(),
        "every corpus string went through the adapter"
    );
}

#[derive(Props, Clone, PartialEq)]
struct Both {
    state: DataState,
    file: DataSummary,
    load: TemplateLoad,
}

fn both(case: Both) -> Element {
    rsx! {
        DataStepView { state: case.state, choices: ReadChoices::default(), on_event: |_| {} }
        TemplateStepView { file: case.file, load: case.load, on_event: |_| {} }
    }
}

// ---- keyboard ----------------------------------------------------------------------------------

/// The text of the event log of a logging view.
fn log_of(dom: &VirtualDom) -> String {
    let html = dioxus_ssr::render(dom);
    let at = html.find("id=\"log\">").map_or(html.len(), |i| i + 9);
    html[at..].split('<').next().unwrap_or_default().to_owned()
}

#[test]
fn escape_cancels_reading() {
    install_test_converter();
    let state = DataState::Reading {
        name: display_text("big.csv", 80),
        size_bytes: None,
    };
    let mut dom = VirtualDom::new_with_props(
        logging_data_case,
        DataCase {
            state,
            choices: ReadChoices::default(),
        },
    );
    let edits = dom.rebuild_to_vec();
    assert_eq!(log_of(&dom), "");
    let reading = element_id(&edits, "data-reading");
    // Another key does nothing; Escape cancels.
    dom.runtime()
        .handle_event("keydown", key_event(Key::Character("a".into())), reading);
    dom.render_immediate(&mut Mutations::default());
    assert_eq!(log_of(&dom), "");
    dom.runtime()
        .handle_event("keydown", key_event(Key::Escape), reading);
    dom.render_immediate(&mut Mutations::default());
    assert_eq!(log_of(&dom), "Cancel;");
    // The Cancel button is a real button, first in line, so Enter on it presses it.
    let page = dioxus_ssr::render(&dom);
    assert!(
        page.contains("id=\"data-cancel\" type=\"button\""),
        "{page}"
    );
}

#[test]
fn arrows_and_enter_on_the_match_list() {
    install_test_converter();
    let load = TemplateLoad::Ready(step_of(&[("A", 880), ("B", 860), ("C", 840)], None));
    let mut dom = VirtualDom::new_with_props(
        logging_template_case,
        TemplateCase {
            file: summary_with(|_| {}),
            load,
        },
    );
    let edits = dom.rebuild_to_vec();
    let list = element_id(&edits, "tpl-list");
    let active = |dom: &VirtualDom| {
        let page = dioxus_ssr::render(dom);
        let at = page
            .find("aria-activedescendant=\"")
            .expect("an active option")
            + 23;
        page[at..].split('"').next().unwrap_or_default().to_owned()
    };
    assert_eq!(active(&dom), "tpl-opt-0");
    let press = |dom: &mut VirtualDom, key: Key| {
        dom.runtime().handle_event("keydown", key_event(key), list);
        dom.render_immediate(&mut Mutations::default());
    };
    press(&mut dom, Key::ArrowDown);
    assert_eq!(active(&dom), "tpl-opt-1");
    press(&mut dom, Key::ArrowDown);
    press(&mut dom, Key::ArrowDown);
    assert_eq!(
        active(&dom),
        "tpl-opt-2",
        "the cursor stops at the last match"
    );
    // Enter selects the match under the cursor; nothing was selected by moving.
    assert_eq!(log_of(&dom), "");
    press(&mut dom, Key::Enter);
    assert_eq!(log_of(&dom), "Select(2);");
    press(&mut dom, Key::ArrowUp);
    press(&mut dom, Key::Character(" ".into()));
    assert_eq!(log_of(&dom), "Select(2);Select(1);");
    press(&mut dom, Key::Home);
    assert_eq!(active(&dom), "tpl-opt-0");
    press(&mut dom, Key::End);
    assert_eq!(active(&dom), "tpl-opt-2");
    press(&mut dom, Key::ArrowUp);
    press(&mut dom, Key::ArrowUp);
    press(&mut dom, Key::ArrowUp);
    assert_eq!(active(&dom), "tpl-opt-0", "and at the first");
    // The list is one tab stop and is a listbox of options.
    let page = dioxus_ssr::render(&dom);
    assert!(
        page.contains("role=\"listbox\"") && page.contains("tabindex=\"0\""),
        "{page}"
    );
    assert_eq!(page.matches("role=\"option\"").count(), 3);
}

/// The ids of the buttons of a rendered page, in document order.
fn button_ids(page: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut rest = page;
    while let Some(at) = rest.find("<button") {
        let tag_end = rest[at..].find('>').map_or(rest.len(), |e| at + e);
        let tag = &rest[at..tag_end];
        if let Some(i) = tag.find("id=\"") {
            found.push(
                tag[i + 4..]
                    .split('"')
                    .next()
                    .unwrap_or_default()
                    .to_owned(),
            );
        }
        rest = &rest[tag_end..];
    }
    found
}

#[test]
fn tab_order_follows_the_page_and_every_action_is_a_real_button() {
    // Every action of every built state is a `button` of type button, never a div with a click.
    for (name, state) in data_states() {
        let page = render_data(state, ReadChoices::default());
        for tag in page.split("<button").skip(1) {
            let tag = tag.split('>').next().unwrap_or_default();
            assert!(tag.contains("type=\"button\""), "{name}: {tag}");
        }
        // Only 0 and -1 tab stops: the order is the document order.
        for stop in page.split("tabindex=\"").skip(1) {
            let value = stop.split('"').next().unwrap_or_default();
            assert!(value == "0" || value == "-1", "{name}: tabindex {value}");
        }
        assert!(
            page.matches("<h2").count() <= 1,
            "{name}: one heading per state"
        );
    }
    // The order for a loaded file: choose another file, (banner actions), more rows, Next.
    let page = render_data(
        loaded(
            summary_with(|p| {
                p.header_why = HeaderWhy::Detected;
                p.header_needs_confirmation = true;
            }),
            false,
            false,
            false,
        ),
        ReadChoices::default(),
    );
    assert_eq!(
        button_ids(&page),
        ["data-choose", "data-more", "data-next"],
        "the banner's own button has no id: {page}"
    );
    let at = |needle: &str| page.find(needle).unwrap_or_else(|| panic!("{needle}"));
    assert!(at("id=\"data-choose\"") < at("Use this") && at("Use this") < at("id=\"data-more\""));
    assert!(
        at("id=\"data-more\"") < at("id=\"data-format\"")
            && at("id=\"data-header\"") < at("id=\"data-next\"")
    );
    // Step 2: Change file, the list (one tab stop), Back, Next.
    let page = render_template(TemplateLoad::Ready(step_of(&[("A", 960)], None)));
    let at = |needle: &str| page.find(needle).unwrap_or_else(|| panic!("{needle}"));
    assert!(
        at("id=\"tpl-change-file\"") < at("id=\"tpl-list\"")
            && at("id=\"tpl-list\"") < at("id=\"tpl-back\"")
    );
    assert!(at("id=\"tpl-back\"") < at("id=\"tpl-next\""));
    // Next is a button that Enter presses once it is enabled, and is disabled before.
    assert!(
        !page.contains("id=\"tpl-next\" type=\"button\" disabled"),
        "{page}"
    );
    let page = render_template(TemplateLoad::Ready(step_of(
        &[("A", 880), ("B", 870)],
        None,
    )));
    assert!(
        page.contains("id=\"tpl-next\" type=\"button\" disabled=true"),
        "{page}"
    );
}

// ---- the workspace against the fake API --------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum Script {
    /// Choose a file, then go on to step 2.
    PickAndNext,
    /// Pick, change a setting, then cancel the dialog the second time.
    PickThenChoices,
    /// Pick, say the file changed, then Next.
    Changed,
    /// The dialog is cancelled.
    Cancelled,
    /// Choose the dropped file.
    Dropped,
    /// Pick, Next, Back, then Next again.
    BackAndForth,
    /// Pick, then ask for more rows twelve times.
    ManyRows,
    /// Choose while the dialog of an earlier Choose is still up.
    DoublePick,
    /// Next while the ranking is slow, then Back and a new file; the old ranking comes in late.
    StaleRanking,
}

thread_local! {
    /// The gate a script opens (the fake holds a call until then).
    static GATE: std::cell::RefCell<Option<reyin_editor_core::screens::fakes::Gate>> =
        const { std::cell::RefCell::new(None) };
}

/// Give the other tasks a turn.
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

#[derive(Props, Clone, PartialEq)]
struct Scripted {
    script: Script,
    dropped: Option<DroppedFile>,
}

fn scripted(case: Scripted) -> Element {
    let ctx = use_hook(Ctx::new);
    let mut out = use_signal(String::new);
    let script = case.script;
    let dropped = case.dropped.clone();
    use_hook(move || {
        spawn(async move {
            match script {
                Script::PickAndNext => {
                    ctx.data_event(DataEvent::Choose, None).await;
                    ctx.data_event(DataEvent::Next, None).await;
                }
                Script::PickThenChoices => {
                    ctx.data_event(DataEvent::Choose, None).await;
                    let choices = ReadChoices {
                        header: HeaderChoice::Absent,
                        ..ReadChoices::default()
                    };
                    ctx.data_event(DataEvent::Choices(choices), None).await;
                }
                Script::Changed => {
                    ctx.data_event(DataEvent::Choose, None).await;
                    ctx.data_event(DataEvent::Next, None).await;
                }
                Script::Cancelled => ctx.data_event(DataEvent::Choose, None).await,
                Script::Dropped => ctx.data_event(DataEvent::ChooseDropped, dropped).await,
                Script::BackAndForth => {
                    ctx.data_event(DataEvent::Choose, None).await;
                    ctx.data_event(DataEvent::Next, None).await;
                    ctx.template_event(TemplateEvent::Back);
                    ctx.data_event(DataEvent::Next, None).await;
                }
                Script::ManyRows => {
                    ctx.data_event(DataEvent::Choose, None).await;
                    for _ in 0..12 {
                        ctx.data_event(DataEvent::MoreRows, None).await;
                    }
                }
                Script::DoublePick => {
                    let first = spawn(ctx.data_event(DataEvent::Choose, None));
                    for _ in 0..3 {
                        yield_now().await;
                    }
                    // The dialog is still up: this one is ignored, at once.
                    ctx.data_event(DataEvent::Choose, None).await;
                    GATE.with(|g| g.borrow().as_ref().map(|g| g.open()));
                    for _ in 0..10 {
                        yield_now().await;
                    }
                    let _ = first;
                }
                Script::StaleRanking => {
                    ctx.data_event(DataEvent::Choose, None).await;
                    let _slow = spawn(ctx.data_event(DataEvent::Next, None));
                    for _ in 0..5 {
                        yield_now().await;
                    }
                    // Back, and the person chooses a file again, while the ranking is still running.
                    ctx.template_event(TemplateEvent::Back);
                    ctx.data_event(DataEvent::Choose, None).await;
                    // The slow ranking now comes in.
                    GATE.with(|g| g.borrow().as_ref().map(|g| g.open()));
                    for _ in 0..20 {
                        yield_now().await;
                    }
                    out.set(format!(
                        "template={:?} step={}",
                        ctx.job.peek().template().map(|t| t.key.index()),
                        ctx.step.peek().number()
                    ));
                }
            }
        });
    });
    rsx! {
        WorkspaceBody { ctx, dropped: case.dropped }
        span { id: "out", "{out}" }
    }
}

fn run_script(
    script: Script,
    fake: &Rc<FakeBatchApi>,
    dropped: Option<DroppedFile>,
) -> (VirtualDom, String) {
    host::install(Host {
        batch: fake.clone(),
        automation: Rc::new(FakeAutomationApi::new()),
    });
    let mut dom = VirtualDom::new_with_props(scripted, Scripted { script, dropped });
    dom.rebuild_in_place();
    drive(&mut dom);
    let page = dioxus_ssr::render(&dom);
    host::uninstall();
    (dom, page)
}

#[test]
fn the_workspace_picks_reads_and_ranks_through_the_fake_api() {
    let fake = Rc::new(FakeBatchApi::new());
    let (_dom, page) = run_script(Script::PickAndNext, &fake, None);
    // Step 2 is on screen with the file's line and the ranked cards.
    assert!(
        page.contains("Choose a template") && page.contains("orders.csv"),
        "{page}"
    );
    assert!(
        page.contains("Shipping label") && page.contains("96% fit"),
        "{page}"
    );
    assert!(
        page.contains("aria-selected=\"true\""),
        "the strong match is selected: {page}"
    );
    // The stepper shows step 1 as done and step 2 as the current one.
    assert!(
        page.contains("class=\"step done\"") && page.contains("class=\"step active\""),
        "{page}"
    );
    // The calls: the dialog, the read, the unchanged check, the ranking. Nothing else.
    let calls = fake.calls();
    assert_eq!(calls[0], Call::PickFile { with_hint: false });
    assert!(matches!(calls[1], Call::ReadData(c) if c == ReadChoices::default()));
    assert_eq!(calls[2], Call::CheckUnchanged);
    assert_eq!(calls[3], Call::RankTemplates);
    assert_eq!(calls.len(), 4, "{calls:?}");
}

#[test]
fn changing_a_setting_reads_the_same_file_again_and_a_cancelled_dialog_reads_nothing() {
    let fake = Rc::new(FakeBatchApi::new());
    let (_dom, page) = run_script(Script::PickThenChoices, &fake, None);
    let reads: Vec<Call> = fake
        .calls()
        .into_iter()
        .filter(|c| matches!(c, Call::ReadData(_)))
        .collect();
    assert_eq!(reads.len(), 2, "{reads:?}");
    assert!(matches!(reads[1], Call::ReadData(c) if c.header == HeaderChoice::Absent));
    assert!(page.contains("Check your file"), "{page}");
    // A cancelled dialog: no read, no state change.
    let fake = Rc::new(FakeBatchApi::new());
    fake.script_pick(Ok(None));
    let (_dom, page) = run_script(Script::Cancelled, &fake, None);
    assert!(
        fake.calls().iter().all(|c| !matches!(c, Call::ReadData(_))),
        "{:?}",
        fake.calls()
    );
    assert!(page.contains("Pick your data file"), "{page}");
}

#[test]
fn a_file_that_changed_on_disk_stops_next_until_it_is_reloaded_or_kept() {
    let fake = Rc::new(FakeBatchApi::new());
    fake.script_unchanged(Err(
        ApiError::new(ApiErrorKind::Refused).with_code(ApiError::CODE_FILE_CHANGED)
    ));
    let (_dom, page) = run_script(Script::Changed, &fake, None);
    assert!(
        page.contains("changed on your computer") && page.contains("Reload the file"),
        "{page}"
    );
    assert!(
        page.contains("Pick your data file") || page.contains("Check your file"),
        "{page}"
    );
    assert!(
        !page.contains("Choose a template"),
        "still on step 1: {page}"
    );
    assert!(!fake.calls().contains(&Call::RankTemplates));
}

#[test]
fn back_is_safe_and_a_second_next_ranks_again() {
    let fake = Rc::new(FakeBatchApi::new());
    let (_dom, page) = run_script(Script::BackAndForth, &fake, None);
    assert!(page.contains("Choose a template"), "{page}");
    let ranks = fake
        .calls()
        .iter()
        .filter(|c| **c == Call::RankTemplates)
        .count();
    assert_eq!(ranks, 2);
    // Going back read nothing and released nothing.
    assert_eq!(
        fake.calls()
            .iter()
            .filter(|c| matches!(c, Call::ReadData(_)))
            .count(),
        1
    );
    assert!(!fake.calls().contains(&Call::ReleaseData));
}

#[test]
fn a_dropped_file_opens_the_dialog_with_a_hint_and_reads_only_what_the_dialog_returns() {
    let dropped = DroppedFile {
        name: display_text("elsewhere.csv", 80),
        path: PathBuf::from("/etc/passwd"),
    };
    let fake_drop = Rc::new(FakeBatchApi::new());
    fake_drop.script_pick(Ok(None));
    let (_dom, page) = run_script(Script::Dropped, &fake_drop, Some(dropped));
    assert_eq!(
        fake_drop
            .calls()
            .iter()
            .filter(|c| **c == Call::PickFile { with_hint: true })
            .count(),
        1
    );
    assert!(
        fake_drop
            .calls()
            .iter()
            .all(|c| !matches!(c, Call::ReadData(_)))
    );
    assert!(page.contains("Choose the file you dropped"), "{page}");
}

#[test]
fn a_failed_read_shows_the_failure_and_releases_nothing_it_does_not_hold() {
    let fake = Rc::new(FakeBatchApi::new());
    let mut error = ApiError::new(ApiErrorKind::Limit);
    error.code = Some("E-LIMIT-ROWS");
    fake.script_read(Err(error));
    let (_dom, page) = run_script(Script::Cancelled, &fake, None);
    assert!(
        page.contains("This file is too big") && page.contains("The limit is 100,000 rows."),
        "{page}"
    );
    // An empty file is an error state, and the table the host kept is released.
    let fake = Rc::new(FakeBatchApi::new());
    let empty = summary_with(|p| {
        p.rows = 0;
        p.table = TableHandle::issue(1);
    });
    fake.script_read(Ok(empty));
    let (_dom, page) = run_script(Script::Cancelled, &fake, None);
    assert!(page.contains("This file is empty"), "{page}");
    assert!(fake.calls().contains(&Call::ReleaseData));
}

#[test]
fn a_hostile_fake_walks_both_steps_without_a_sink() {
    for (index, raw) in XSS_CORPUS.iter().enumerate() {
        let fake = Rc::new(FakeBatchApi::hostile(index));
        let (_dom, page) = run_script(Script::PickAndNext, &fake, None);
        let text = display_text(raw, 120);
        if text.as_str().contains('<') {
            assert!(
                !page.contains(text.as_str()),
                "corpus #{index} reached the page as markup"
            );
        }
        assert!(
            !page.contains("<script") && !page.contains("<iframe") && !page.contains("<img"),
            "#{index}: {page}"
        );
    }
}

#[test]
fn the_fake_hint_never_carries_a_path_to_read() {
    // The hint is a folder and a clean name; `FileHandle` has no path (core test), and the fake
    // refuses a handle it did not make.
    let hint = reyin_editor_core::screens::batch::data_step::FileHint::from_dropped(
        &PathBuf::from("/tmp/x/y.csv"),
    );
    assert_eq!(hint.folder, Some(PathBuf::from("/tmp/x")));
    let fake = FakeBatchApi::new();
    let fut = reyin_editor_core::screens::BatchApi::read_data(
        &fake,
        FileHandle::issue(77),
        ReadChoices::default(),
    );
    let mut fut = std::pin::pin!(fut);
    let std::task::Poll::Ready(result) = fut
        .as_mut()
        .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
    else {
        panic!("the fake never waits");
    };
    assert_eq!(
        result.expect_err("unknown handle").kind,
        ApiErrorKind::NotFound
    );
}

#[test]
fn dragging_a_file_over_the_empty_workspace_shows_the_release_state() {
    fn drag_case() -> Element {
        let ctx = use_hook(Ctx::new);
        use_hook(|| *crate::screens::state::DRAGGING.write() = true);
        rsx! { WorkspaceBody { ctx, dropped: None } }
    }
    let mut dom = VirtualDom::new(drag_case);
    dom.rebuild_in_place();
    let page = dioxus_ssr::render(&dom);
    assert!(page.contains("Release to choose the file"), "{page}");
    assert!(
        page.contains("You confirm the file in the next window"),
        "{page}"
    );
}

fn out_of(page: &str) -> String {
    let at = page.find("id=\"out\">").map_or(page.len(), |i| i + 9);
    page[at..].split('<').next().unwrap_or_default().to_owned()
}

#[test]
fn rows_kept_and_drawn_stop_at_the_cap_and_the_text_is_true() {
    let fake = Rc::new(FakeBatchApi::new());
    fake.script_rows(
        (1..=1500u64)
            .map(|n| RowView::new(n, n + 1, &["x", "y"]))
            .collect(),
    );
    fake.script_read(Ok(summary_with(|p| p.rows = 1500)));
    let (_dom, page) = run_script(Script::ManyRows, &fake, None);
    // 1,000 rows are drawn (and the header row), however many times more was asked.
    assert_eq!(page.matches("<tr").count(), 1001, "{page}");
    assert!(
        page.contains("Showing 1,000 of 1,500 rows. The list stops at 1,000 rows; every row of the file is used when you print."),
        "{page}"
    );
    assert!(
        !page.contains("id=\"data-more\""),
        "no button at the cap: {page}"
    );
    // No page was asked for past the cap, and none was longer than a page.
    for call in fake.calls() {
        if let Call::DataRows { from_row, limit } = call {
            assert!(
                from_row < 1000 && limit <= 100 && from_row + u64::from(limit) <= 1000,
                "{call:?}"
            );
        }
    }
    // Below the cap the button is there and the line has no stop.
    let fake = Rc::new(FakeBatchApi::new());
    let (_dom, page) = run_script(Script::Cancelled, &fake, None);
    assert!(
        page.contains("id=\"data-more\"") && page.contains("Showing 6 of 142 rows."),
        "{page}"
    );
    assert!(!page.contains("The list stops"), "{page}");
}

#[test]
fn a_second_choose_while_the_dialog_is_up_is_ignored() {
    let fake = Rc::new(FakeBatchApi::new());
    let gate = fake.hold_pick();
    GATE.with(|g| *g.borrow_mut() = Some(gate));
    let (_dom, page) = run_script(Script::DoublePick, &fake, None);
    let picks = fake
        .calls()
        .iter()
        .filter(|c| matches!(c, Call::PickFile { .. }))
        .count();
    assert_eq!(picks, 1, "{:?}", fake.calls());
    let reads = fake
        .calls()
        .iter()
        .filter(|c| matches!(c, Call::ReadData(_)))
        .count();
    assert_eq!(reads, 1, "the one dialog led to one read");
    assert!(page.contains("Check your file"), "{page}");
}

#[test]
fn a_ranking_that_comes_in_after_back_and_a_new_file_is_dropped() {
    let fake = Rc::new(FakeBatchApi::new());
    let gate = fake.hold_ranking();
    GATE.with(|g| *g.borrow_mut() = Some(gate));
    let (_dom, page) = run_script(Script::StaleRanking, &fake, None);
    // The late ranking (a strong match, which would have been selected) wrote nothing into the
    // new job, and the screen is on step 1.
    assert_eq!(out_of(&page), "template=None step=1", "{page}");
    assert!(
        page.contains("Check your file") && !page.contains("Choose a template"),
        "{page}"
    );
    assert_eq!(
        fake.calls()
            .iter()
            .filter(|c| **c == Call::RankTemplates)
            .count(),
        1
    );
}

#[test]
fn a_build_without_a_dialog_says_so_on_screen() {
    let fake = Rc::new(FakeBatchApi::new());
    fake.script_pick(Err(
        ApiError::new(ApiErrorKind::Unavailable).with_code(ApiError::CODE_NO_DIALOG)
    ));
    let (_dom, page) = run_script(Script::Cancelled, &fake, None);
    assert!(
        page.contains("We could not open the file picker") && page.contains("no file dialog"),
        "{page}"
    );
    assert!(!page.contains("We could not read this file"), "{page}");
}

fn drop_banner_state(state: DataState) -> String {
    #[derive(Props, Clone, PartialEq)]
    struct C {
        state: DataState,
    }
    fn case(c: C) -> Element {
        rsx! {
            DataStepView {
                state: c.state,
                choices: ReadChoices::default(),
                on_event: |_| {},
                dropped: Some(display_text("elsewhere.csv", 80)),
            }
        }
    }
    let mut dom = VirtualDom::new_with_props(case, C { state });
    dom.rebuild_in_place();
    dioxus_ssr::render(&dom)
}

#[test]
fn a_file_dropped_while_a_file_or_an_error_is_shown_still_offers_the_dialog() {
    for (name, state) in data_states() {
        let page = drop_banner_state(state.clone());
        let shows_banner = matches!(state, DataState::Loaded(_) | DataState::Failed(_));
        assert_eq!(
            page.contains("Choose the file you dropped") && page.contains("Nothing was read"),
            shows_banner,
            "{name}: {page}"
        );
    }
    // On step 2 as well; the banner's button is the dialog, not a read.
    let mut dom = VirtualDom::new_with_props(
        template_with_drop,
        TemplateCase {
            file: summary_with(|_| {}),
            load: TemplateLoad::Ready(step_of(&[("A", 960)], None)),
        },
    );
    dom.rebuild_in_place();
    let page = dioxus_ssr::render(&dom);
    assert!(
        page.contains("Choose the file you dropped") && page.contains("elsewhere.csv"),
        "{page}"
    );
}

fn template_with_drop(case: TemplateCase) -> Element {
    rsx! {
        TemplateStepView {
            file: case.file,
            load: case.load,
            on_event: |_| {},
            dropped: Some(display_text("elsewhere.csv", 80)),
        }
    }
}

#[test]
fn a_saved_mapping_banner_follows_the_selected_card() {
    let same = PresetView::new("Weekly orders", PresetShape::SameColumns, Some(4), 4);
    let matches = vec![card(0, "A", 880, None), card(1, "B", 870, Some(same))];
    let mut step = TemplateStep::new(TemplateRanking::new(matches, 2, 0));
    // Close matches, the mapping is on card B: no banner while nothing is selected...
    let page = render_template(TemplateLoad::Ready(step.clone()));
    assert!(
        !page.contains("We know this file") && page.contains("Saved mapping: Weekly orders"),
        "{page}"
    );
    // ...and the banner and the toggle appear once B is selected.
    step.select(1);
    let page = render_template(TemplateLoad::Ready(step.clone()));
    assert!(
        page.contains("We know this file") && page.contains("Use the saved mapping"),
        "{page}"
    );
    assert!(!page.contains("Why nothing is picked"), "{page}");
    step.use_saved_mapping(true);
    assert!(render_template(TemplateLoad::Ready(step)).contains("aria-pressed=\"true\""));
}

// ---- focus -------------------------------------------------------------------------------------

/// Mount `component` with `props`, send the "mounted" event to the element called `label` and let
/// the focus request run; returns the elements that were asked to take focus.
fn focus_requests<P: Clone + 'static>(
    component: fn(P) -> Element,
    props: P,
    labels: &[&str],
) -> Vec<String> {
    install_test_converter();
    let _ = crate::inspector_tests::take_focus_requests();
    let mut dom = VirtualDom::new_with_props(component, props);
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
fn a_step_or_state_that_appears_asks_for_focus_on_its_heading() {
    use super::HEADING_ID;
    let state_of = |name: &str| {
        data_states()
            .into_iter()
            .find(|(n, _)| *n == name)
            .map(|(_, s)| s)
            .expect("a state")
    };
    // Step 1 after a read: the loaded file, and an error, and the empty state.
    for name in [
        "data-4-loaded",
        "data-10-cannot-read",
        "data-1-empty",
        "data-16-changed",
    ] {
        let asked = focus_requests(
            data_case,
            DataCase {
                state: state_of(name),
                choices: ReadChoices::default(),
            },
            &[HEADING_ID],
        );
        assert_eq!(asked, [HEADING_ID], "{name}");
    }
    // Step 2.
    let asked = focus_requests(
        template_case,
        TemplateCase {
            file: summary_with(|_| {}),
            load: TemplateLoad::Ready(step_of(&[("A", 960)], None)),
        },
        &[HEADING_ID],
    );
    assert_eq!(asked, [HEADING_ID]);
    // The later steps.
    fn later(_: ()) -> Element {
        rsx! { super::stepper::LaterStep { step: reyin_editor_core::screens::batch::job::Step::Map, on_back: |_| {} } }
    }
    assert_eq!(focus_requests(later, (), &[HEADING_ID]), [HEADING_ID]);
    // While reading, Cancel takes the focus and the heading does not (Esc and Enter work at once).
    let reading = state_of("data-3-reading");
    let asked = focus_requests(
        data_case,
        DataCase {
            state: reading,
            choices: ReadChoices::default(),
        },
        &[HEADING_ID, "data-cancel"],
    );
    assert_eq!(asked, ["data-cancel"]);
}

#[test]
fn the_heading_is_a_focus_target_that_is_not_a_tab_stop() {
    let page = render_data(data_states().remove(4).1, ReadChoices::default());
    assert!(
        page.contains("id=\"batch-step-heading\"") && page.contains("tabindex=\"-1\""),
        "{page}"
    );
}
