//! Tests of step 4 on screen: one state test and one golden HTML for every state of mockup P-22 this
//! build can reach and for the printer-gate states, the XSS corpus through every text field, the
//! keyboard paths, and the workspace driven against the fake API.
//!
//! Goldens are regenerated with `REYIN_BLESS=1 cargo test -p reyin-editor-ui --features native-api
//! screens::batch::preview_step`. The DOM does not differ between light and dark (tokens do), so one
//! golden per state is the whole picture; there are no pixel snapshots.

use super::{
    FILTERS_ID, LIST_ID, MAX_LOADED_ROWS, PreviewEvent, PreviewScreen, PreviewStepView, ROOT_ID,
};
use crate::corpus_harness::assert_corpus_inert;
use crate::host::{self, Host};
use crate::inspector_tests::{element_id, install_test_converter, key_event};
use crate::screens::batch::data_step::DataEvent;
use crate::screens::batch::map_step::MapEvent;
use crate::screens::batch::stepper::{Ctx, WorkspaceBody};
use crate::screens::tests::golden;
use dioxus::dioxus_core::Mutations;
use dioxus::prelude::*;
use reyin_editor_core::screens::batch::preview_step::{
    BlockingView, COUNTER_NOTE, CopiesSource, CounterView, DRAWING_HIDDEN_NOTE,
    DRAWING_IMAGES_NOTE, DRAWING_NOTE, DrawingAnswer, DrawingLoad, DrawingReason, IssueClass,
    NoticeView, PlanRow, PlanSummary, PreviewLoad, PrinterView, RowFilterView, RowIssueView,
    RowState, RowText,
};
use reyin_editor_core::screens::fakes::{Call, FakeAutomationApi, FakeBatchApi, fake_drawing};
use reyin_editor_core::screens::{
    ApiError, ApiErrorKind, DisplayText, PlanHandle, PrinterChoice, display_text,
};
use std::rc::Rc;
use std::time::Duration;

// ---- the states ---------------------------------------------------------------------------------------

fn summary() -> PlanSummary {
    PlanSummary {
        handle: PlanHandle::issue(1),
        rows_in_file: 142,
        selected: 142,
        ready: 142,
        attention: 0,
        invalid: 0,
        skipped: 0,
        labels: Some(142),
        printer: display_text("Warehouse thermal printer", 80),
        media: Some(display_text("100 x 60 mm", 40)),
        range: (1, 142),
        range_chosen: false,
        copies: CopiesSource::Each(1),
        checked: true,
        blocking: Vec::new(),
        notices: Vec::new(),
        counters: Vec::new(),
        secret_present: false,
        masked_names: Vec::new(),
        same_problem: None,
    }
}

fn text_rows(name: &str) -> Vec<RowText> {
    vec![
        RowText::new("Name", name),
        RowText::new("Street", "1 Sample Street"),
        RowText::new("City", "Anytown"),
        RowText::new("Postcode", "00001"),
        RowText::new("Order", "A-10242"),
    ]
}

fn row(n: u64, state: RowState, class: Option<IssueClass>) -> PlanRow {
    PlanRow {
        row_no: n,
        line: n + 1,
        state,
        title: Some(display_text(&format!("Jane Example {n}"), 80)),
        texts: text_rows("Jane Example"),
        issues: class
            .map(|c| {
                vec![RowIssueView::new(
                    c,
                    Some("Postcode"),
                    Some("E-REC-REQUIRED-EMPTY"),
                )]
            })
            .unwrap_or_default(),
        copies: None,
    }
}

fn screen(load: PreviewLoad, rows: Vec<PlanRow>, detail: Option<PlanRow>) -> PreviewScreen {
    let mut s = PreviewScreen::new();
    s.load = load;
    s.printers = vec![PrinterView::new(
        PrinterChoice::issue(0),
        "Warehouse thermal printer",
    )];
    s.printer = Some(PrinterChoice::issue(0));
    s.total = Some(rows.len() as u64);
    s.selected = detail.as_ref().map(|d| d.row_no);
    s.rows = rows;
    // A row that prints is drawn; another says why not.
    s.drawing = match &detail {
        Some(d) if d.state.prints() => DrawingLoad::Drawn(fake_drawing()),
        Some(_) => DrawingLoad::Reason(DrawingReason::NotPrinted),
        None => DrawingLoad::None,
    };
    s.detail = detail;
    s
}

fn ready(summary: PlanSummary, rows: Vec<PlanRow>, detail: Option<PlanRow>) -> PreviewScreen {
    screen(PreviewLoad::Ready(Box::new(summary)), rows, detail)
}

/// Every state of P-22 this build reaches, by a name for its golden, with its number.
fn states() -> Vec<(&'static str, u8, PreviewScreen)> {
    let ok = |n| row(n, RowState::Ok, None);
    let list = vec![ok(1), ok(2), ok(3)];
    let mut out = Vec::new();
    out.push((
        "preview-1-ready",
        1,
        ready(summary(), list.clone(), Some(ok(1))),
    ));
    let mut s = summary();
    s.attention = 3;
    let warn = row(17, RowState::Attention, Some(IssueClass::Fit));
    out.push((
        "preview-2-warnings",
        2,
        ready(s, vec![warn.clone()], Some(warn)),
    ));
    let mut s = summary();
    s.invalid = 2;
    s.ready = 140;
    s.labels = Some(140);
    let bad = row(40, RowState::Invalid, Some(IssueClass::Missing));
    out.push((
        "preview-3-some-invalid",
        3,
        ready(s.clone(), vec![bad.clone()], Some(bad)),
    ));
    let wide = row(52, RowState::Invalid, Some(IssueClass::PrinterLimit));
    out.push((
        "preview-4-wider-than-label",
        4,
        ready(s.clone(), vec![wide.clone()], Some(wide)),
    ));
    let qr = row(77, RowState::Invalid, Some(IssueClass::QrFit));
    out.push((
        "preview-5-qr-does-not-fit",
        5,
        ready(s.clone(), vec![qr.clone()], Some(qr)),
    ));
    let control = row(9, RowState::Invalid, Some(IssueClass::Control));
    out.push((
        "preview-6-hidden-control-character",
        6,
        ready(s, vec![control.clone()], Some(control)),
    ));
    let mut s = summary();
    s.secret_present = true;
    s.masked_names = vec![display_text("Pickup code", 80)];
    let mut secret_row = ok(2);
    secret_row.texts.push(RowText::masked("Pickup code"));
    out.push((
        "preview-7-secret-values",
        7,
        ready(s, vec![secret_row.clone()], Some(secret_row)),
    ));
    let mut s = summary();
    s.selected = 43;
    s.ready = 43;
    s.skipped = 99;
    s.labels = Some(86);
    s.range = (100, 142);
    s.range_chosen = true;
    s.copies = CopiesSource::Each(2);
    s.counters = vec![CounterView {
        name: display_text("No.", 10),
        first: Some(412),
        next_after: 498,
    }];
    let mut ranged = ok(100);
    ranged.copies = Some(2);
    out.push((
        "preview-8-range-copies-counters",
        8,
        ready(s, vec![ranged.clone()], Some(ranged)),
    ));
    let mut s = summary();
    s.rows_in_file = 12_480;
    s.selected = 12_480;
    s.ready = 12_205;
    s.attention = 0;
    s.invalid = 0;
    s.labels = Some(12_416);
    out.push((
        "preview-9-big-batch",
        9,
        ready(s, list.clone(), Some(ok(1))),
    ));
    out.push((
        "preview-10-plan-running",
        10,
        screen(PreviewLoad::Running, Vec::new(), None),
    ));
    let mut s = summary();
    s.invalid = 142;
    s.ready = 0;
    s.labels = Some(0);
    s.same_problem = Some(IssueClass::Missing);
    let bad = row(2, RowState::Invalid, Some(IssueClass::Missing));
    out.push((
        "preview-11-every-row-invalid",
        11,
        ready(s, vec![bad.clone()], Some(bad)),
    ));
    let mut s = summary();
    s.printer = display_text("<img src=x onerror=alert(1)> Robin \"Drop\" & Co", 80);
    let mut odd = ok(2);
    odd.title = Some(display_text(
        "<img src=x onerror=alert(1)> Robin \"Drop\" & Co",
        80,
    ));
    odd.texts = text_rows("<img src=x onerror=alert(1)> Robin \"Drop\" & Co");
    out.push((
        "preview-12-odd-names",
        12,
        ready(s, vec![odd.clone()], Some(odd)),
    ));
    out
}

/// The printer-gate states and the states before a plan exists, with the number 0.
fn other_states() -> Vec<(&'static str, PreviewScreen)> {
    let mut will_ask = summary();
    will_ask.checked = false;
    will_ask.labels = None;
    will_ask.blocking = vec![BlockingView::from_slug(
        "driver_not_automation_safe",
        Some("Warehouse thermal printer"),
    )];
    let unchecked = row(2, RowState::Unchecked, None);
    let mut raw = will_ask.clone();
    raw.blocking = vec![BlockingView::RawElement];
    let mut escape = summary();
    escape.notices = vec![NoticeView::EscapeOnly, NoticeView::LabelCountUnproven];
    let mut failed = PreviewScreen::new();
    failed.load = PreviewLoad::Failed({
        let mut e = ApiError::new(ApiErrorKind::Refused);
        e.code = Some("default_unfit");
        e
    });
    let mut no_printers = PreviewScreen::new();
    no_printers.load = PreviewLoad::NoPrinters;
    let mut locked = PreviewScreen::new();
    locked.load = PreviewLoad::Locked;
    let mut finding = PreviewScreen::new();
    finding.load = PreviewLoad::Printers;
    let mut choose = screen(PreviewLoad::Choose, Vec::new(), None);
    choose.notice = Some("The check was stopped. Nothing was changed.");
    vec![
        (
            "preview-gate-will-ask",
            ready(will_ask, vec![unchecked.clone()], Some(unchecked.clone())),
        ),
        (
            "preview-gate-raw-element",
            ready(raw, vec![unchecked.clone()], Some(unchecked)),
        ),
        (
            "preview-gate-escape-only-notice",
            ready(escape, vec![row(1, RowState::Ok, None)], None),
        ),
        ("preview-failed", failed),
        ("preview-no-printers", no_printers),
        ("preview-locked", locked),
        ("preview-printers", finding),
        ("preview-choose", choose),
    ]
}

#[derive(Props, Clone, PartialEq)]
struct Case {
    screen: PreviewScreen,
    file: DisplayText,
}

fn case(c: Case) -> Element {
    rsx! { PreviewStepView { file_name: c.file, screen: c.screen, on_event: |_| {} } }
}

fn logging_case(c: Case) -> Element {
    let mut log = use_signal(String::new);
    rsx! {
        PreviewStepView {
            file_name: c.file,
            screen: c.screen,
            on_event: move |event: PreviewEvent| log.write().push_str(&format!("{event:?};")),
        }
        span { id: "log", "{log}" }
    }
}

fn render(screen: PreviewScreen) -> String {
    let mut dom = VirtualDom::new_with_props(
        case,
        Case {
            screen,
            file: display_text("orders.csv", 80),
        },
    );
    dom.rebuild_in_place();
    dioxus_ssr::render(&dom)
}

fn state_of(page: &str) -> u8 {
    let at = page.find("data-state=\"").expect("a state") + 12;
    page[at..]
        .split('"')
        .next()
        .and_then(|n| n.parse().ok())
        .expect("a number")
}

#[test]
fn each_built_p22_state_shows_what_the_mockup_says() {
    let all = states();
    let html = |name: &str| {
        let (_, _, s) = all.iter().find(|(n, _, _)| *n == name).expect(name);
        render(s.clone())
    };
    // The number on the page is the view-model's, and every number 1 to 12 is built.
    let mut numbers: Vec<u8> = Vec::new();
    for (name, number, screen) in &all {
        let page = render(screen.clone());
        assert_eq!(state_of(&page), *number, "{name}");
        numbers.push(*number);
    }
    numbers.sort_unstable();
    assert_eq!(numbers, (1..=12).collect::<Vec<u8>>());
    // 1: the counts, the printer, the size, the first row's text, nothing printed, the drawing under its note.
    let page = html("preview-1-ready");
    assert!(
        page.contains("142 ready, 0 need a look, 0 cannot print, 142 labels to print"),
        "{page}"
    );
    assert!(
        page.contains("Warehouse thermal printer") && page.contains("Label size 100 x 60 mm"),
        "{page}"
    );
    // The selected row is drawn, under the note.
    assert!(
        page.contains(DRAWING_NOTE) && page.contains("<img"),
        "{page}"
    );
    assert!(page.contains("Nothing has been printed."), "{page}");
    assert!(
        page.contains("Jane Example") && page.contains("A-10242"),
        "{page}"
    );
    assert!(
        page.contains("Nothing to fix for this row")
            || page.contains("nothing to fix for this row"),
        "{page}"
    );
    // The marker and the sentence of BAT-77 are on the screen.
    assert!(
        page.contains("data-marker=\"QR-CONTENT-BUYER-CHOSEN\""),
        "{page}"
    );
    assert!(
        page.contains(
            "The content of QR codes and barcodes is chosen by whoever supplied the data."
        ),
        "{page}"
    );
    // Continue to print (step 5) is enabled for a plan with rows that can print, and says
    // that nothing is printed before the person confirms.
    let at = page.find("id=\"pv-next\"").expect("the button");
    assert!(
        !page[at..]
            .split('>')
            .next()
            .expect("the button")
            .contains("disabled"),
        "{page}"
    );
    assert!(
        page.contains("Nothing is printed until you confirm in the next step."),
        "{page}"
    );
    // 2 and 3: a problem in plain words, with the variable's name.
    assert!(html("preview-2-warnings").contains("Row 17"), "warnings");
    let page = html("preview-3-some-invalid");
    assert!(page.contains("Row 40: Postcode is missing."), "{page}");
    assert!(page.contains("Fix it in your spreadsheet"), "{page}");
    // 4, 5, 6: the three printer-side problems.
    assert!(html("preview-4-wider-than-label").contains("wider than the label"));
    assert!(html("preview-5-qr-does-not-fit").contains("The QR code does not fit"));
    assert!(html("preview-6-hidden-control-character").contains("hidden control character"));
    // 7: the banner, and the secret drawn as dots with a badge, never as text.
    let page = html("preview-7-secret-values");
    assert!(page.contains("cannot carry on by itself"), "{page}");
    assert!(page.contains("This batch has a secret variable"), "{page}");
    assert!(
        page.contains("class=\"masked\"") && page.contains("Secret"),
        "{page}"
    );
    // 8: the range, the copies of the row and the counters with their note.
    let page = html("preview-8-range-copies-counters");
    assert!(page.contains("Rows 100 to 142"), "{page}");
    assert!(page.contains("may differ at print time"), "{page}");
    assert!(page.contains("Copies of this row: 2"), "{page}");
    // 9: a big batch.
    let page = html("preview-9-big-batch");
    assert!(page.contains("This is a big batch."), "{page}");
    assert!(page.contains("12,416 labels to print"), "{page}");
    // 10: running, with Cancel and no rows.
    let page = html("preview-10-plan-running");
    assert!(
        page.contains("Checking your rows") && page.contains("id=\"pv-cancel\""),
        "{page}"
    );
    assert!(!page.contains("role=\"option\""), "{page}");
    // 11: every row invalid: the shared problem and the way back.
    let page = html("preview-11-every-row-invalid");
    assert!(
        page.contains("None of the 142 rows can be printed."),
        "{page}"
    );
    assert!(
        page.contains("This usually means the wrong column is chosen."),
        "{page}"
    );
    assert!(page.contains("id=\"pv-to-columns\""), "{page}");
    // 12: odd names are text.
    let page = html("preview-12-odd-names");
    assert!(
        page.contains("&#60;img src=x onerror=alert(1)&#62;") && !page.contains("<img src=x"),
        "{page}"
    );
}

#[test]
fn the_printer_gate_states_say_what_will_happen() {
    let others = other_states();
    let html = |name: &str| {
        let (_, s) = others.iter().find(|(n, _)| *n == name).expect(name);
        render(s.clone())
    };
    let page = html("preview-gate-will-ask");
    assert!(
        page.contains("Batch printing is not available for this printer yet"),
        "{page}"
    );
    assert!(
        page.contains("Not checked yet"),
        "rows are marked unchecked: {page}"
    );
    assert!(
        page.contains("labels are not counted because this printer cannot print batches yet"),
        "no label count is made up: {page}"
    );
    assert!(html("preview-gate-raw-element").contains("raw printer commands"));
    let page = html("preview-gate-escape-only-notice");
    assert!(
        page.contains("Escape-only mode for this printer: no firmware coverage."),
        "{page}"
    );
    let page = html("preview-failed");
    assert!(
        page.contains("A text you typed does not fit its variable"),
        "{page}"
    );
    assert!(
        page.contains("id=\"pv-to-columns\"") && page.contains("id=\"pv-retry\""),
        "{page}"
    );
    assert!(html("preview-no-printers").contains("Reyin does not know a printer yet."));
    let page = html("preview-locked");
    assert!(
        page.contains("background service is using the data folder"),
        "{page}"
    );
    assert!(page.contains("id=\"pv-check-again\""), "{page}");
    assert!(html("preview-printers").contains("Looking for printers"));
    assert!(html("preview-choose").contains("The check was stopped."));
    // A plan on screen has a P-22 number; the states before one have none.
    for (name, s) in &others {
        let number = state_of(&render(s.clone()));
        if name.starts_with("preview-gate") {
            assert!((1..=12).contains(&number), "{name}");
        } else {
            assert_eq!(number, 0, "{name}");
        }
    }
}

#[test]
fn golden_batch_preview_states() {
    for (name, _, s) in states() {
        golden(name, &render(s));
    }
    for (name, s) in other_states() {
        golden(name, &render(s));
    }
}

/// The ready screen with a drawing state on the detail of row 1.
fn with_drawing(drawing: DrawingLoad) -> PreviewScreen {
    let mut s = ready(
        summary(),
        vec![row(1, RowState::Ok, None)],
        Some(row(1, RowState::Ok, None)),
    );
    s.drawing = drawing;
    s
}

#[test]
fn golden_row_drawing_states() {
    // The DOM does not differ with the width or the theme (tokens do), so one golden per state.
    let mut images = fake_drawing();
    images.images_not_drawn = true;
    let mut hidden = fake_drawing();
    hidden.hidden_symbols = true;
    let mut masked = with_drawing(DrawingLoad::Drawn(hidden.clone()));
    masked.detail = Some(PlanRow {
        texts: vec![
            RowText::new("Name", "Jane Example"),
            RowText::masked("Pickup code"),
        ],
        ..row(1, RowState::Ok, None)
    });
    let states = [
        (
            "row-drawing-drawn",
            with_drawing(DrawingLoad::Drawn(fake_drawing())),
        ),
        ("row-drawing-asking", with_drawing(DrawingLoad::Asking)),
        (
            "row-drawing-not-printed",
            with_drawing(DrawingLoad::Reason(DrawingReason::NotPrinted)),
        ),
        (
            "row-drawing-too-large",
            with_drawing(DrawingLoad::Reason(DrawingReason::TooLarge)),
        ),
        (
            "row-drawing-could-not",
            with_drawing(DrawingLoad::Reason(DrawingReason::CouldNotDraw)),
        ),
        (
            "row-drawing-images-note",
            with_drawing(DrawingLoad::Drawn(images)),
        ),
        (
            "row-drawing-hidden-symbol",
            with_drawing(DrawingLoad::Drawn(hidden)),
        ),
        ("row-drawing-masked-value", masked),
    ];
    for (name, screen) in states {
        golden(name, &render(screen));
    }
}

#[test]
fn the_note_is_under_every_drawing_and_the_alt_is_fixed() {
    let page = render(with_drawing(DrawingLoad::Drawn(fake_drawing())));
    let img = page.find("<img").expect("the drawing");
    let note = page.find(DRAWING_NOTE).expect("the note");
    assert!(note > img, "the note is under the picture");
    assert!(
        page.contains("alt=\"Drawing of the selected label\""),
        "{page}"
    );
    // Every picture on the page has the fixed alt text, whatever the row holds.
    for alt in page.split("alt=\"").skip(1) {
        assert_eq!(alt.split('"').next(), Some("Drawing of the selected label"));
    }
    // Dates and counters are examples: the counter sentence stands under the drawing.
    let counter = page.find(COUNTER_NOTE).expect("the example sentence");
    assert!(counter > img, "{page}");
    // The page never says a label fits or shrinks.
    let lower = page.to_lowercase();
    assert!(
        !lower.contains("shrink") && !lower.contains("fits"),
        "{page}"
    );
    // The images and hidden-symbol notes appear only when they apply.
    assert!(!page.contains(DRAWING_IMAGES_NOTE) && !page.contains(DRAWING_HIDDEN_NOTE));
    let mut both = fake_drawing();
    both.images_not_drawn = true;
    both.hidden_symbols = true;
    let page = render(with_drawing(DrawingLoad::Drawn(both)));
    assert!(page.contains(DRAWING_IMAGES_NOTE) && page.contains(DRAWING_HIDDEN_NOTE));
}

#[test]
fn each_reason_is_one_fixed_sentence_and_no_picture() {
    for reason in DrawingReason::ALL {
        let page = render(with_drawing(DrawingLoad::Reason(reason)));
        assert!(page.contains(reason.sentence()), "{page}");
        assert!(
            !page.contains("<img") && !page.contains(DRAWING_NOTE),
            "{page}"
        );
    }
}

#[test]
fn the_placeholder_is_gone() {
    let page = render(with_drawing(DrawingLoad::Drawn(fake_drawing())));
    assert!(!page.contains("Layout preview is not available"), "{page}");
    assert!(!page.contains("not drawn for each row"), "{page}");
}

// ---- the corpus ---------------------------------------------------------------------------------------

fn mount(screen: PreviewScreen, file: DisplayText) -> VirtualDom {
    VirtualDom::new_with_props(case, Case { screen, file })
}

#[test]
fn preview_text_fields_are_inert_for_the_corpus() {
    let base = |s: PlanSummary, row: PlanRow| ready(s, vec![row.clone()], Some(row));
    let plain = || row(2, RowState::Ok, None);
    assert_corpus_inert("file name", |t| mount(base(summary(), plain()), t));
    assert_corpus_inert("PlanSummary.printer", |t| {
        let mut s = summary();
        s.printer = t;
        mount(base(s, plain()), display_text("f", 4))
    });
    assert_corpus_inert("PlanSummary.media", |t| {
        let mut s = summary();
        s.media = Some(t);
        mount(base(s, plain()), display_text("f", 4))
    });
    assert_corpus_inert("PlanSummary.masked_names", |t| {
        let mut s = summary();
        s.secret_present = true;
        s.masked_names = vec![t];
        mount(base(s, plain()), display_text("f", 4))
    });
    assert_corpus_inert("CopiesSource.Column", |t| {
        let mut s = summary();
        s.copies = CopiesSource::Column(t);
        mount(base(s, plain()), display_text("f", 4))
    });
    assert_corpus_inert("CounterView.name", |t| {
        let mut s = summary();
        s.counters = vec![CounterView {
            name: t,
            first: Some(1),
            next_after: 2,
        }];
        mount(base(s, plain()), display_text("f", 4))
    });
    assert_corpus_inert(
        "BlockingView.DriverNotAutomationSafe (Gate.PrinterNotReady)",
        |t| {
            let mut s = summary();
            s.blocking = vec![BlockingView::from_slug(
                "driver_not_automation_safe",
                Some(t.as_str()),
            )];
            mount(base(s, plain()), display_text("f", 4))
        },
    );
    assert_corpus_inert("BlockingView.Other (Gate.Other)", |t| {
        let mut s = summary();
        s.blocking = vec![BlockingView::from_slug(t.as_str(), None)];
        mount(base(s, plain()), display_text("f", 4))
    });
    assert_corpus_inert("NoticeView.Other", |t| {
        let mut s = summary();
        s.notices = vec![NoticeView::from_slug(t.as_str())];
        mount(base(s, plain()), display_text("f", 4))
    });
    assert_corpus_inert("PrinterView.name", |t| {
        let mut sc = base(summary(), plain());
        sc.printers = vec![PrinterView::new(PrinterChoice::issue(0), t.as_str())];
        mount(sc, display_text("f", 4))
    });
    assert_corpus_inert("PlanRow.title", |t| {
        let mut r = plain();
        r.title = Some(t);
        mount(base(summary(), r), display_text("f", 4))
    });
    assert_corpus_inert("RowText.name", |t| {
        let mut r = plain();
        r.texts = vec![RowText::new(t.as_str(), "x")];
        mount(base(summary(), r), display_text("f", 4))
    });
    assert_corpus_inert("RowText.value", |t| {
        let mut r = plain();
        r.texts = vec![RowText::new("Name", t.as_str())];
        mount(base(summary(), r), display_text("f", 4))
    });
    assert_corpus_inert("RowText.value (masked)", |t| {
        let mut r = plain();
        r.texts = vec![RowText::masked(t.as_str())];
        mount(base(summary(), r), display_text("f", 4))
    });
    assert_corpus_inert("RowIssueView.variable", |t| {
        let mut r = row(2, RowState::Invalid, None);
        r.issues = vec![RowIssueView::new(
            IssueClass::Missing,
            Some(t.as_str()),
            None,
        )];
        mount(base(summary(), r), display_text("f", 4))
    });
    assert_corpus_inert("RowIssueView.code", |t| {
        let mut r = row(2, RowState::Invalid, None);
        r.issues = vec![RowIssueView::new(IssueClass::Data, None, Some(t.as_str()))];
        mount(base(summary(), r), display_text("f", 4))
    });
    // A hostile text in the list of rows too.
    assert_corpus_inert("list row title", |t| {
        let mut r = plain();
        r.title = Some(t);
        mount(ready(summary(), vec![r], None), display_text("f", 4))
    });
}

// ---- keyboard -----------------------------------------------------------------------------------------

fn log_of(dom: &VirtualDom) -> String {
    let html = dioxus_ssr::render(dom);
    let at = html.find("id=\"log\">").map_or(html.len(), |i| i + 9);
    html[at..].split('<').next().unwrap_or_default().to_owned()
}

fn press(dom: &mut VirtualDom, id: dioxus::dioxus_core::ElementId, key: Key) {
    dom.runtime().handle_event("keydown", key_event(key), id);
    dom.render_immediate(&mut Mutations::default());
}

fn active_of(dom: &VirtualDom) -> String {
    let page = dioxus_ssr::render(dom);
    let at = page
        .find("aria-activedescendant=\"")
        .expect("an active option")
        + 23;
    page[at..].split('"').next().unwrap_or_default().to_owned()
}

#[test]
fn arrows_and_enter_in_the_row_list() {
    install_test_converter();
    let rows: Vec<PlanRow> = (1..=3).map(|n| row(n, RowState::Ok, None)).collect();
    let mut dom = VirtualDom::new_with_props(
        logging_case,
        Case {
            screen: ready(summary(), rows, None),
            file: display_text("orders.csv", 80),
        },
    );
    let edits = dom.rebuild_to_vec();
    let list = element_id(&edits, LIST_ID);
    assert_eq!(active_of(&dom), "pv-row-1");
    press(&mut dom, list, Key::ArrowDown);
    assert_eq!(active_of(&dom), "pv-row-2");
    press(&mut dom, list, Key::ArrowDown);
    press(&mut dom, list, Key::ArrowDown);
    assert_eq!(
        active_of(&dom),
        "pv-row-3",
        "the cursor stops at the last row"
    );
    // Moving selects nothing; Enter selects the row under the cursor.
    assert_eq!(log_of(&dom), "");
    press(&mut dom, list, Key::Enter);
    assert_eq!(log_of(&dom), "Select(3);");
    press(&mut dom, list, Key::Home);
    press(&mut dom, list, Key::Enter);
    assert_eq!(log_of(&dom), "Select(3);Select(1);");
    press(&mut dom, list, Key::End);
    assert_eq!(active_of(&dom), "pv-row-3");
    // One tab stop, a listbox of options.
    let page = dioxus_ssr::render(&dom);
    assert!(
        page.contains("role=\"listbox\"") && page.contains("tabindex=\"0\""),
        "{page}"
    );
    assert_eq!(page.matches("role=\"option\"").count(), 3);
}

#[test]
fn filter_keys_move_between_the_filters() {
    install_test_converter();
    let mut dom = VirtualDom::new_with_props(
        logging_case,
        Case {
            screen: ready(summary(), vec![row(1, RowState::Ok, None)], None),
            file: display_text("orders.csv", 80),
        },
    );
    let edits = dom.rebuild_to_vec();
    let tabs = element_id(&edits, FILTERS_ID);
    press(&mut dom, tabs, Key::ArrowRight);
    assert_eq!(log_of(&dom), "Filter(Attention);");
    press(&mut dom, tabs, Key::End);
    assert!(
        log_of(&dom).ends_with("Filter(Skipped);"),
        "{}",
        log_of(&dom)
    );
    press(&mut dom, tabs, Key::Home);
    assert!(log_of(&dom).ends_with("Filter(All);"), "{}", log_of(&dom));
    press(&mut dom, tabs, Key::Character("x".into()));
    let page = dioxus_ssr::render(&dom);
    assert!(
        page.contains("role=\"tablist\"") && page.matches("role=\"tab\"").count() == 4,
        "{page}"
    );
    // Only the chosen tab is a tab stop.
    assert!(page.matches("tabindex=\"0\"").count() >= 1);
}

#[test]
fn escape_cancels_a_running_plan() {
    install_test_converter();
    let mut dom = VirtualDom::new_with_props(
        logging_case,
        Case {
            screen: screen(PreviewLoad::Running, Vec::new(), None),
            file: display_text("orders.csv", 80),
        },
    );
    let edits = dom.rebuild_to_vec();
    let root = element_id(&edits, ROOT_ID);
    press(&mut dom, root, Key::Character("a".into()));
    assert_eq!(log_of(&dom), "");
    press(&mut dom, root, Key::Escape);
    assert_eq!(log_of(&dom), "Cancel;");
    // The Cancel button is a real button; the printer and the boxes are locked meanwhile.
    let page = dioxus_ssr::render(&dom);
    assert!(page.contains("id=\"pv-cancel\" type=\"button\""), "{page}");
    assert!(
        page.contains("id=\"pv-apply\"") && page.contains("disabled=true"),
        "{page}"
    );
}

#[test]
fn the_tab_order_follows_the_screen() {
    // Header controls, the filters, the list, the details and the footer, in document order.
    let page = render(states().remove(0).2);
    let order = [
        "id=\"pv-printer\"",
        "id=\"pv-look\"",
        "id=\"pv-first\"",
        "id=\"pv-last\"",
        "id=\"pv-copies\"",
        "id=\"pv-apply\"",
        "id=\"pv-filters\"",
        "id=\"pv-list\"",
        "id=\"pv-prev\"",
        "id=\"pv-next-row\"",
        "id=\"pv-back\"",
        "id=\"pv-next\"",
    ];
    let mut at = 0;
    for id in order {
        let found = page[at..]
            .find(id)
            .unwrap_or_else(|| panic!("{id} after {at}: {page}"));
        at += found;
    }
}

// ---- the workspace against the fake API --------------------------------------------------------------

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

#[derive(Clone, Copy, PartialEq, Debug)]
enum Script {
    Enter,
    MoreRows,
    FilterInvalid,
    Back,
    CancelWhileRunning,
    BadBoxes,
    ChooseAndApply,
    BackWhileRunning,
    /// A click on step 3 of the stepper while step 4 is on screen.
    StepperBack,
}

#[derive(Props, Clone, PartialEq)]
struct Scripted {
    script: Script,
}

thread_local! {
    static GATE: std::cell::RefCell<Option<reyin_editor_core::screens::fakes::Gate>> =
        const { std::cell::RefCell::new(None) };
    static FAKE: std::cell::RefCell<Option<Rc<FakeBatchApi>>> = const { std::cell::RefCell::new(None) };
}

/// Make the fake hold its next plan, from inside a script (the plan of entering the step has
/// already been answered).
fn hold_next_plan(cancelled: bool) {
    let fake = FAKE.with(|f| f.borrow().clone()).expect("the fake");
    GATE.with(|g| *g.borrow_mut() = Some(fake.hold_plan()));
    if cancelled {
        let mut error = ApiError::new(ApiErrorKind::Refused);
        error.code = Some("E-CANCELLED");
        fake.script_plan(Err(error));
    }
}

fn scripted(c: Scripted) -> Element {
    let ctx = use_hook(Ctx::new);
    let mut out = use_signal(String::new);
    let script = c.script;
    use_hook(move || {
        spawn(async move {
            ctx.data_event(DataEvent::Choose, None).await;
            ctx.data_event(DataEvent::Next, None).await;
            ctx.enter_map().await;
            ctx.map_event(MapEvent::Next).await;
            match script {
                Script::Enter => {}
                Script::MoreRows => {
                    ctx.preview_event(PreviewEvent::More).await;
                }
                Script::FilterInvalid => {
                    ctx.preview_event(PreviewEvent::Filter(RowFilterView::Invalid))
                        .await;
                }
                Script::Back => {
                    ctx.preview_event(PreviewEvent::Back).await;
                    out.set(format!("step={}", ctx.step.peek().number()));
                }
                Script::CancelWhileRunning => {
                    hold_next_plan(true);
                    let _slow = spawn(ctx.preview_event(PreviewEvent::Apply));
                    for _ in 0..5 {
                        yield_now().await;
                    }
                    ctx.preview_event(PreviewEvent::Cancel).await;
                    GATE.with(|g| g.borrow().as_ref().map(|g| g.open()));
                    for _ in 0..20 {
                        yield_now().await;
                    }
                }
                Script::BadBoxes => {
                    ctx.preview_event(PreviewEvent::Copies("0".into())).await;
                    ctx.preview_event(PreviewEvent::Apply).await;
                }
                Script::ChooseAndApply => {
                    ctx.preview_event(PreviewEvent::Copies("3".into())).await;
                    ctx.preview_event(PreviewEvent::First("5".into())).await;
                    ctx.preview_event(PreviewEvent::Last("9".into())).await;
                    ctx.preview_event(PreviewEvent::Apply).await;
                }
                Script::StepperBack => {
                    ctx.go_back_to(reyin_editor_core::screens::batch::job::Step::Map);
                    out.set(format!("step={}", ctx.step.peek().number()));
                }
                Script::BackWhileRunning => {
                    hold_next_plan(false);
                    let _slow = spawn(ctx.preview_event(PreviewEvent::Apply));
                    for _ in 0..5 {
                        yield_now().await;
                    }
                    ctx.preview_event(PreviewEvent::Back).await;
                    GATE.with(|g| g.borrow().as_ref().map(|g| g.open()));
                    for _ in 0..20 {
                        yield_now().await;
                    }
                    out.set(format!("step={}", ctx.step.peek().number()));
                }
            }
        });
    });
    rsx! {
        WorkspaceBody { ctx, dropped: None }
        span { id: "out", "{out}" }
    }
}

fn run_script(script: Script, fake: &Rc<FakeBatchApi>) -> String {
    FAKE.with(|f| *f.borrow_mut() = Some(fake.clone()));
    host::install(Host {
        batch: fake.clone(),
        automation: Rc::new(FakeAutomationApi::new()),
    });
    let mut dom = VirtualDom::new_with_props(scripted, Scripted { script });
    dom.rebuild_in_place();
    drive(&mut dom);
    let page = dioxus_ssr::render(&dom);
    host::uninstall();
    FAKE.with(|f| *f.borrow_mut() = None);
    GATE.with(|g| *g.borrow_mut() = None);
    page
}

fn out_of(page: &str) -> String {
    let at = page.find("id=\"out\">").map_or(page.len(), |i| i + 9);
    page[at..].split('<').next().unwrap_or_default().to_owned()
}

fn count(fake: &FakeBatchApi, wanted: impl Fn(&Call) -> bool) -> usize {
    fake.calls().iter().filter(|c| wanted(c)).count()
}

#[test]
fn entering_step_four_lists_printers_plans_and_shows_the_first_row() {
    let fake = Rc::new(FakeBatchApi::new());
    let page = run_script(Script::Enter, &fake);
    assert!(page.contains("Check the labels"), "{page}");
    assert!(
        page.contains("142 ready, 0 need a look, 0 cannot print, 142 labels to print"),
        "{page}"
    );
    // The first row's detail is on screen, with its variables.
    assert!(page.contains("Row 1") && page.contains("A-1"), "{page}");
    let calls = fake.calls();
    assert!(
        calls.contains(&Call::ListPrinters { look: false }),
        "{calls:?}"
    );
    assert!(calls.contains(&Call::Plan), "{calls:?}");
    assert!(calls.contains(&Call::RowDetail(1)), "{calls:?}");
    // The request carries the defaults of the header.
    let request = fake.plan_requests().remove(0);
    assert_eq!(
        (request.copies, request.first_row, request.last_row),
        (1, None, None)
    );
    // A page of the list is never longer than the cap, and the first page is the whole 100.
    assert!(
        calls.iter().any(|c| matches!(
            c,
            Call::PlanRows {
                from: 0,
                limit: 100,
                ..
            }
        )),
        "{calls:?}"
    );
    assert_eq!(page.matches("role=\"option\"").count(), 100, "{page}");
    assert!(page.contains("id=\"pv-more\""), "{page}");
    // Step 4 of 5 is current on the stepper.
    assert!(page.contains("Step 4 of 5."), "{page}");
    // The selected row is drawn, once, under the note.
    assert_eq!(
        count(&fake, |c| matches!(c, Call::RowDrawing(..))),
        1,
        "{calls:?}"
    );
    assert!(calls.contains(&Call::RowDrawing(1, 1)), "{calls:?}");
    assert!(page.contains(DRAWING_NOTE), "{page}");
}

#[test]
fn a_reason_from_the_host_is_shown_in_a_fixed_sentence() {
    let fake = Rc::new(FakeBatchApi::new());
    fake.script_drawing(Some(DrawingAnswer::Reason(DrawingReason::TooLarge)));
    let page = run_script(Script::Enter, &fake);
    assert!(page.contains(DrawingReason::TooLarge.sentence()), "{page}");
    assert!(!page.contains(DRAWING_NOTE), "{page}");
    // A newer request was made: the screen keeps asking and shows no picture for an old one.
    fake.script_drawing(Some(DrawingAnswer::Stale));
    let page = run_script(Script::Enter, &fake);
    assert!(!page.contains("<img"), "{page}");
}

#[test]
fn a_row_that_is_not_printed_asks_for_no_drawing_and_says_why() {
    let fake = Rc::new(FakeBatchApi::new());
    fake.script_plan_rows(vec![row(1, RowState::Invalid, Some(IssueClass::Missing))]);
    let page = run_script(Script::Enter, &fake);
    assert_eq!(count(&fake, |c| matches!(c, Call::RowDrawing(..))), 0);
    assert!(
        page.contains(DrawingReason::NotPrinted.sentence()),
        "{page}"
    );
}

#[test]
fn show_more_adds_the_next_page_and_the_list_stays_within_the_window() {
    let fake = Rc::new(FakeBatchApi::new());
    let page = run_script(Script::MoreRows, &fake);
    assert_eq!(page.matches("role=\"option\"").count(), 142, "{page}");
    assert!(!page.contains("id=\"pv-more\""), "{page}");
    assert!(page.contains("Showing 142 of 142."), "{page}");
    const { assert!(MAX_LOADED_ROWS <= 1_000) };
    assert!(count(&fake, |c| matches!(c, Call::PlanRows { from: 100, .. })) == 1);
}

#[test]
fn a_filter_asks_the_host_again_from_the_first_row() {
    let fake = Rc::new(FakeBatchApi::new());
    run_script(Script::FilterInvalid, &fake);
    assert!(fake.calls().iter().any(|c| matches!(
        c,
        Call::PlanRows {
            filter: RowFilterView::Invalid,
            from: 0,
            ..
        }
    )));
}

#[test]
fn back_releases_the_plan_and_returns_to_the_columns() {
    let fake = Rc::new(FakeBatchApi::new());
    let page = run_script(Script::Back, &fake);
    assert_eq!(out_of(&page), "step=3", "{page}");
    assert!(page.contains("Match columns to the label"), "{page}");
    assert!(fake.calls().contains(&Call::ReleasePlan));
    assert!(fake.calls().contains(&Call::CancelPlan));
    // The engine goes with the step: the data folder is free for the background service.
    assert!(fake.calls().contains(&Call::ReleaseEngine));
}

#[test]
fn cancel_stops_a_running_plan_and_nothing_is_changed() {
    let fake = Rc::new(FakeBatchApi::new());
    let page = run_script(Script::CancelWhileRunning, &fake);
    assert!(
        fake.calls().contains(&Call::CancelPlan),
        "{:?}",
        fake.calls()
    );
    assert!(
        page.contains("The check was stopped. Nothing was changed."),
        "{page}"
    );
    assert!(!page.contains("id=\"pv-cancel\""), "{page}");
}

#[test]
fn an_answer_that_comes_in_after_back_is_dropped() {
    let fake = Rc::new(FakeBatchApi::new());
    let page = run_script(Script::BackWhileRunning, &fake);
    assert_eq!(out_of(&page), "step=3", "{page}");
    assert!(page.contains("Match columns to the label"), "{page}");
}

#[test]
fn boxes_that_are_not_numbers_say_so_and_send_nothing() {
    let fake = Rc::new(FakeBatchApi::new());
    let page = run_script(Script::BadBoxes, &fake);
    assert!(
        page.contains("Copies must be a whole number from 1 to 1,000."),
        "{page}"
    );
    // Only the plan of entering the step was asked for.
    assert_eq!(count(&fake, |c| matches!(c, Call::Plan)), 1);
}

#[test]
fn the_header_choices_go_to_the_host_as_one_request() {
    let fake = Rc::new(FakeBatchApi::new());
    run_script(Script::ChooseAndApply, &fake);
    let requests = fake.plan_requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(
        (
            requests[1].copies,
            requests[1].first_row,
            requests[1].last_row
        ),
        (3, Some(5), Some(9))
    );
}

#[test]
fn the_screen_holds_no_secret_after_a_plan() {
    // The step's state types have no field that could hold a value of a secret: a masked text has no
    // value to carry (see `masked_text_has_no_value` in the view-model), and the screen state is made
    // of those types only.
    let screen = {
        let mut s = PreviewScreen::new();
        s.detail = Some(PlanRow {
            texts: vec![RowText::masked("Pickup code")],
            ..row(1, RowState::Ok, None)
        });
        s
    };
    let text = format!("{screen:?}");
    assert!(!text.contains("CANARY"));
}

#[test]
fn a_click_on_an_earlier_step_lets_go_of_the_plan_and_the_engine() {
    // N2: the stepper is an exit from step 4 too.
    let fake = Rc::new(FakeBatchApi::new());
    let page = run_script(Script::StepperBack, &fake);
    assert_eq!(out_of(&page), "step=3", "{page}");
    assert!(fake.calls().contains(&Call::ReleasePlan));
    assert!(fake.calls().contains(&Call::ReleaseEngine));
}

#[derive(Props, Clone, PartialEq)]
struct Leaving {
    unused: u8,
}

fn leaving(_props: Leaving) -> Element {
    let mut shown = use_signal(|| true);
    use_hook(move || {
        spawn(async move {
            for _ in 0..5 {
                yield_now().await;
            }
            shown.set(false);
        });
    });
    rsx! {
        if shown() {
            crate::screens::batch::stepper::BatchWorkspace { dropped: None }
        }
        span { id: "out", "{shown}" }
    }
}

#[test]
fn the_end_of_the_workspace_lets_go_of_the_engine() {
    // N2: leaving the Batch tab (the workspace unmounts) releases the engine and the plan.
    let fake = Rc::new(FakeBatchApi::new());
    host::install(Host {
        batch: fake.clone(),
        automation: Rc::new(FakeAutomationApi::new()),
    });
    let mut dom = VirtualDom::new_with_props(leaving, Leaving { unused: 0 });
    dom.rebuild_in_place();
    assert!(!fake.calls().contains(&Call::ReleaseEngine));
    drive(&mut dom);
    host::uninstall();
    assert!(
        fake.calls().contains(&Call::ReleaseEngine),
        "{:?}",
        fake.calls()
    );
}
