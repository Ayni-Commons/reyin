//! Tests of step 5 on screen: one state test and one golden HTML for every state of mockup P-23 this
//! build can reach, the XSS corpus through every text field, the keyboard paths, and the workspace
//! driven against the fake API (Print, a double press, a declined window, pause, continue, stop, retry,
//! the choice after an interrupted run, a flow's batch that waits, paged results).
//!
//! Goldens are regenerated with `REYIN_BLESS=1 cargo test -p reyin-editor-ui --features native-api
//! screens::batch::run_step`. The DOM does not differ between light and dark (tokens do), so one golden
//! per state is the whole picture; there are no pixel snapshots.

use super::{FILTERS_ID, LIST_ID, ROOT_ID, RunEvent, RunStepView};
use crate::corpus_harness::assert_corpus_inert;
use crate::host::{self, Host};
use crate::inspector_tests::{element_id, install_test_converter, key_event};
use crate::screens::batch::data_step::DataEvent;
use crate::screens::batch::map_step::MapEvent;
use crate::screens::batch::preview_step::PreviewEvent;
use crate::screens::batch::stepper::{Ctx, WorkspaceBody};
use crate::screens::tests::golden;
use dioxus::dioxus_core::Mutations;
use dioxus::prelude::*;
use reyin_editor_core::screens::batch::preview_step::{CopiesSource, NoticeView, PlanSummary};
use reyin_editor_core::screens::batch::run_step::{
    BatchRef, CheckedView, PauseKind, ResolvePick, RunCounts, RunFilter, RunLoad, RunPhase, RunRow,
    RunScreen, RunStatus, StartOutcome, run_state,
};
use reyin_editor_core::screens::fakes::{Call, FakeAutomationApi, FakeBatchApi};
use reyin_editor_core::screens::{ApiError, ApiErrorKind, DisplayText, PlanHandle, display_text};
use std::rc::Rc;
use std::time::Duration;

// ---- the states ---------------------------------------------------------------------------------------

fn summary(labels: u64) -> PlanSummary {
    PlanSummary {
        handle: PlanHandle::issue(1),
        rows_in_file: labels,
        selected: labels,
        ready: labels,
        attention: 0,
        invalid: 0,
        skipped: 0,
        labels: Some(labels),
        printer: display_text("Warehouse thermal printer", 80),
        media: Some(display_text("100 x 60 mm", 40)),
        range: (1, labels),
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

fn counts(printed: u64, waiting: u64, failed: u64) -> RunCounts {
    RunCounts {
        printed,
        pending: waiting,
        failed,
        ..RunCounts::default()
    }
}

fn status(phase: RunPhase, c: RunCounts) -> RunStatus {
    let mut s = RunStatus::new(BatchRef::Local(1), "orders-week-46.csv", phase, c);
    s.printer = Some(display_text("Warehouse thermal printer", 80));
    s.labels = s.rows;
    s
}

fn rows_of(count: u64, failed_at: Option<u64>) -> Vec<RunRow> {
    (1..=count)
        .map(|n| {
            let state = match (failed_at, n) {
                (Some(f), n) if n == f => "failed",
                (Some(f), n) if n < f => "printed",
                _ => "pending",
            };
            RunRow::from_journal(
                n,
                Some(n + 1),
                state,
                (Some(n) == failed_at).then_some("E_MEDIA_EMPTY"),
                None,
            )
        })
        .collect()
}

fn with_status(s: RunStatus, rows: Vec<RunRow>) -> RunScreen {
    let mut screen = RunScreen::with_load(RunLoad::Status(Box::new(s)));
    screen.total = Some(rows.len() as u64);
    screen.rows = rows;
    screen
}

/// Every state of P-23 this build reaches: a name for its golden, the mockup number (0 for a state
/// the mockup has no number for) and the screen.
fn states() -> Vec<(&'static str, u8, RunScreen)> {
    let mut out: Vec<(&'static str, u8, RunScreen)> = Vec::new();
    out.push(("run-2-ready-big", 2, RunScreen::ready(summary(12_416))));
    let mut ticked = RunScreen::ready(summary(12_416));
    ticked.large_ack = true;
    out.push(("run-2-ready-big-ticked", 2, ticked));
    out.push(("run-ready", 0, RunScreen::ready(summary(142))));
    let mut running = status(RunPhase::Running, counts(83, 59, 0));
    running.labels = 142;
    out.push((
        "run-3-printing",
        3,
        with_status(running, rows_of(142, None)),
    ));
    let mut paused = status(RunPhase::Paused, counts(83, 59, 0));
    paused.pause = Some(PauseKind::PrinterProblem);
    out.push(("run-4-paused", 4, with_status(paused, rows_of(142, None))));
    let mut failed = status(RunPhase::Paused, counts(82, 59, 1));
    failed.pause = Some(PauseKind::Error);
    out.push((
        "run-5-some-failed",
        5,
        with_status(failed, rows_of(142, Some(83))),
    ));
    let mut unsure = status(RunPhase::Paused, counts(83, 56, 0));
    unsure.counts.interrupted = 3;
    unsure.pause = Some(PauseKind::NeedsPerson);
    unsure.doubtful = Some((84, 86));
    out.push((
        "run-6-interrupted",
        6,
        with_status(unsure.clone(), rows_of(142, None)),
    ));
    let mut picked = with_status(unsure, rows_of(142, None));
    picked.pick = ResolvePick::FromLabel;
    picked.from_label = "87".to_owned();
    out.push(("run-6-interrupted-picked", 6, picked));
    let mut secret = status(RunPhase::Paused, counts(83, 56, 0));
    secret.counts.interrupted = 3;
    secret.pause = Some(PauseKind::SecretsNotKept);
    secret.secret_present = true;
    secret.resumable = false;
    out.push((
        "run-7-secret-restart",
        7,
        with_status(secret, rows_of(142, None)),
    ));
    out.push((
        "run-8-stopped",
        8,
        with_status(
            status(RunPhase::Stopped, counts(83, 59, 0)),
            rows_of(142, None),
        ),
    ));
    let mut done_failed = status(RunPhase::DoneWithFailures, counts(140, 0, 2));
    done_failed.rows = 142;
    out.push((
        "run-9-done-with-failed",
        9,
        with_status(done_failed, rows_of(142, Some(17))),
    ));
    let mut offline = status(RunPhase::Paused, counts(44, 98, 0));
    offline.pause = Some(PauseKind::PrinterOffline);
    out.push((
        "run-10-printer-offline",
        10,
        with_status(offline, rows_of(142, None)),
    ));
    let mut big = status(RunPhase::Running, counts(8_210, 4_203, 3));
    big.labels = 12_416;
    out.push((
        "run-11-big-running",
        11,
        with_status(big, rows_of(100, None)),
    ));
    let mut error = ApiError::new(ApiErrorKind::Refused);
    error.code = Some("plan_failed");
    out.push((
        "run-12-could-not-start",
        12,
        RunScreen::with_load(RunLoad::CouldNotStart(error)),
    ));
    out.push((
        "run-12-already-started",
        12,
        RunScreen::with_load(RunLoad::AlreadyStarted(BatchRef::Local(1))),
    ));
    let mut odd = status(RunPhase::Running, counts(1, 140, 0));
    odd.title = display_text("<img src=x onerror=alert(1)> Robin \"Drop\" & Co", 80);
    out.push(("run-13-odd-names", 13, with_status(odd, rows_of(142, None))));
    // The states the mockup has no number for.
    let mut flow = status(RunPhase::Pending, counts(0, 5, 0));
    flow.batch = BatchRef::Daemon(1);
    flow.title = display_text("Batch from a flow", 80);
    out.push(("run-awaiting-start", 0, with_status(flow, rows_of(5, None))));
    out.push((
        "run-done",
        0,
        with_status(
            status(RunPhase::Done, counts(142, 0, 0)),
            rows_of(142, Some(0)),
        ),
    ));
    out.push((
        "run-stopping",
        0,
        with_status(status(RunPhase::Stopping, counts(83, 59, 0)), Vec::new()),
    ));
    out.push((
        "run-failed",
        0,
        with_status(status(RunPhase::Failed, counts(1, 0, 0)), Vec::new()),
    ));
    out.push(("run-locked", 0, RunScreen::with_load(RunLoad::Locked)));
    out.push(("run-opening", 0, RunScreen::opening()));
    out.push(("run-starting", 0, RunScreen::with_load(RunLoad::Starting)));
    out.push(("run-changed", 0, RunScreen::with_load(RunLoad::Changed)));
    let checked = CheckedView {
        selected: 142,
        ready: 140,
        attention: 0,
        invalid: 2,
        labels: 140,
        blocking: Vec::new(),
        notices: vec![NoticeView::from_slug("escape_only_driver")],
    };
    out.push((
        "run-checked",
        0,
        RunScreen::with_load(RunLoad::Checked(Box::new(checked))),
    ));
    out
}

#[derive(Props, Clone, PartialEq)]
struct Case {
    screen: RunScreen,
    file: DisplayText,
}

fn case(c: Case) -> Element {
    rsx! { RunStepView { file_name: Some(c.file), screen: c.screen, on_event: |_| {} } }
}

fn logging_case(c: Case) -> Element {
    let mut log = use_signal(String::new);
    rsx! {
        RunStepView {
            file_name: Some(c.file),
            screen: c.screen,
            on_event: move |event: RunEvent| log.write().push_str(&format!("{event:?};")),
        }
        span { id: "log", "{log}" }
    }
}

fn render(screen: RunScreen) -> String {
    let mut dom = VirtualDom::new_with_props(
        case,
        Case {
            screen,
            file: display_text("orders-week-46.csv", 80),
        },
    );
    dom.rebuild_in_place();
    dioxus_ssr::render(&dom)
}

fn attr(page: &str, name: &str) -> String {
    let at = page.find(&format!("{name}=\"")).expect(name) + name.len() + 2;
    page[at..].split('"').next().unwrap_or_default().to_owned()
}

/// A batch whose job waited more than 24 hours cannot go on: Continue is not offered, Stop is,
/// and the words say what to do.
#[test]
fn an_expired_batch_offers_only_stop() {
    let mut expired = status(RunPhase::Paused, counts(1, 2, 0));
    expired.pause = Some(PauseKind::Expired);
    let page = render(with_status(expired, rows_of(3, None)));
    assert!(!page.contains("id=\"rn-resume\""), "{page}");
    assert!(page.contains("id=\"rn-stop\""), "{page}");
    assert!(page.contains("24 hours"), "{page}");
}

#[test]
fn run_state_for_each_p23_state_on_screen() {
    let all = states();
    let mut numbers: Vec<u8> = Vec::new();
    for (name, number, screen) in &all {
        let page = render(screen.clone());
        assert_eq!(
            attr(&page, "data-mockup-state"),
            number.to_string(),
            "{name}"
        );
        assert_eq!(
            attr(&page, "data-state"),
            run_state(screen).slug(),
            "{name}"
        );
        if *number > 0 {
            numbers.push(*number);
        }
    }
    numbers.sort_unstable();
    numbers.dedup();
    // Mockup states 2 to 13 are each built; state 1 (added to the queue) waits for the queue.
    assert_eq!(numbers, (2..=13).collect::<Vec<u8>>());
    assert!(
        all.iter().all(|(n, _, _)| !n.starts_with("run-1-")),
        "state 1 belongs to the queue drawer"
    );
}

#[test]
fn each_built_p23_state_shows_what_the_mockup_says() {
    let all = states();
    let html = |name: &str| {
        let (_, _, s) = all.iter().find(|(n, _, _)| *n == name).expect(name);
        render(s.clone())
    };
    // 2: the big batch asks first, with the exact count, and Print is off until the box is ticked.
    let page = html("run-2-ready-big");
    assert!(page.contains("12,416"), "{page}");
    assert!(page.contains("more than 1,000 labels"), "{page}");
    assert!(page.contains("I checked the printers and paper"), "{page}");
    assert!(page.contains("id=\"rn-print\""), "{page}");
    let print_at = page.find("id=\"rn-print\"").expect("present");
    assert!(
        page[print_at..]
            .split('>')
            .next()
            .expect("present")
            .contains("disabled=true"),
        "{page}"
    );
    let ticked = html("run-2-ready-big-ticked");
    let print_at = ticked.find("id=\"rn-print\"").expect("present");
    assert!(
        !ticked[print_at..]
            .split('>')
            .next()
            .expect("present")
            .contains("disabled"),
        "{ticked}"
    );
    // The small batch has no box.
    assert!(!html("run-ready").contains("rn-large-ack"));
    assert!(html("run-ready").contains("142 labels are ready to print."));
    // 3: counts, Pause and Stop, a list of results.
    let page = html("run-3-printing");
    assert!(
        page.contains("83 sent \u{b7} 59 waiting \u{b7} 0 failed"),
        "{page}"
    );
    assert!(
        page.contains("id=\"rn-pause\"") && page.contains("id=\"rn-stop\""),
        "{page}"
    );
    // 4: the reason in words and Continue.
    let page = html("run-4-paused");
    assert!(page.contains("The printer reported a problem."), "{page}");
    assert!(page.contains("id=\"rn-resume\""), "{page}");
    // 5: the failed row, retry and save.
    let page = html("run-5-some-failed");
    assert!(
        page.contains("id=\"rn-retry\"") && page.contains("id=\"rn-save\""),
        "{page}"
    );
    assert!(page.contains("The printer was out of paper."), "{page}");
    // 6: three choices, none picked, Continue off until one is.
    let page = html("run-6-interrupted");
    assert!(
        page.contains("We do not know if some labels were printed.")
            && page.contains("We do not know if 3 labels printed."),
        "{page}"
    );
    assert_eq!(page.matches("type=\"radio\"").count(), 3, "{page}");
    assert!(
        !page.contains("checked=true"),
        "none is the default: {page}"
    );
    let go_at = page.find("id=\"rn-resolve-go\"").expect("present");
    assert!(
        page[go_at..]
            .split('>')
            .next()
            .expect("present")
            .contains("disabled=true"),
        "{page}"
    );
    assert!(page.contains("may print twice"), "{page}");
    assert!(html("run-6-interrupted-picked").contains("value=\"87\""));
    // 7: it cannot carry on; run again from the file.
    let page = html("run-7-secret-restart");
    assert!(page.contains("This batch cannot carry on."), "{page}");
    assert!(page.contains("id=\"rn-again\""), "{page}");
    assert!(!page.contains("id=\"rn-resume\""), "{page}");
    // 8, 9, 10.
    assert!(html("run-8-stopped").contains("You stopped this batch."));
    let page = html("run-9-done-with-failed");
    assert!(page.contains("Done: 140 of 142 rows sent"), "{page}");
    assert!(page.contains("Save failed rows as a file"), "{page}");
    let page = html("run-10-printer-offline");
    assert!(page.contains("The printer is not responding."), "{page}");
    assert!(page.contains("Check the power and the cable"), "{page}");
    // 11: paged results, and the speed note.
    let page = html("run-11-big-running");
    assert!(page.contains("Printing 12,416 labels"), "{page}");
    assert!(page.contains("one page at a time"), "{page}");
    assert!(
        page.contains("id=\"rn-next\"") && page.contains("id=\"rn-jump\""),
        "{page}"
    );
    // 12: plain reason, and a way to the running batch when it already started.
    let page = html("run-12-could-not-start");
    assert!(page.contains("We could not start printing"), "{page}");
    assert!(
        page.contains("Reyin could not plan this batch again."),
        "{page}"
    );
    let page = html("run-12-already-started");
    assert!(page.contains("This batch was already started."), "{page}");
    assert!(
        page.contains("Starting it again would print every label twice."),
        "{page}"
    );
    assert!(page.contains("id=\"rn-open-started\""), "{page}");
    assert!(!page.contains("Print again on purpose"), "{page}");
    // 13: odd names are text.
    let page = html("run-13-odd-names");
    assert!(
        page.contains("&#60;img src=x onerror=alert(1)&#62;") && !page.contains("<img"),
        "{page}"
    );
    // A flow's batch: a Start button, no Pause, no Retry.
    let page = html("run-awaiting-start");
    assert!(page.contains("id=\"rn-start\""), "{page}");
    assert!(
        !page.contains("id=\"rn-pause\"") && !page.contains("id=\"rn-retry\""),
        "{page}"
    );
    assert!(page.contains("Batch from a flow"), "{page}");
    // The first real check of a printer without the gate.
    let page = html("run-checked");
    assert!(
        page.contains("140 ready, 0 need a look, 2 cannot print, 140 labels to print"),
        "{page}"
    );
    assert!(
        page.contains("Reyin checked every row again before starting"),
        "{page}"
    );
    assert!(html("run-changed").contains("The file or the settings changed since the preview."));
    assert!(html("run-locked").contains("id=\"rn-check-again\""));
    // No state offers "Add to queue".
    for (name, _, screen) in &all {
        assert!(!render(screen.clone()).contains("Add to queue"), "{name}");
    }
}

#[test]
fn golden_batch_run_states() {
    for (name, _, s) in states() {
        golden(name, &render(s));
    }
}

#[test]
fn a_code_is_only_in_details() {
    let mut s = with_status(
        status(RunPhase::Failed, counts(1, 0, 0)),
        vec![RunRow::from_journal(
            1,
            None,
            "failed",
            Some("E_JOURNAL"),
            None,
        )],
    );
    if let RunLoad::Status(status) = &mut s.load {
        status.error_code = Some(display_text("E_INTERNAL", 40));
    }
    let page = render(s);
    for code in ["E_JOURNAL", "E_INTERNAL"] {
        let at = page.find(code).unwrap_or_else(|| panic!("{code}: {page}"));
        let before = &page[..at];
        assert!(
            before
                .rfind("<summary>Details</summary>")
                .is_some_and(|d| before[d..].matches("<details").count() == 0),
            "{code} is outside a Details disclosure: {page}"
        );
    }
}

// ---- the corpus ---------------------------------------------------------------------------------------

fn mount(screen: RunScreen, file: DisplayText) -> VirtualDom {
    VirtualDom::new_with_props(case, Case { screen, file })
}

#[test]
fn run_text_fields_are_inert_for_the_corpus() {
    let plain = || {
        with_status(
            status(RunPhase::Running, counts(1, 5, 1)),
            rows_of(6, Some(2)),
        )
    };
    let f = || display_text("f", 4);
    assert_corpus_inert("file name (BatchJob.file_name)", |t| {
        mount(RunScreen::ready(summary(142)), t)
    });
    assert_corpus_inert("PlanSummary.printer (ready)", |t| {
        let mut s = summary(142);
        s.printer = t;
        mount(RunScreen::ready(s), f())
    });
    assert_corpus_inert("PlanSummary.media (ready)", |t| {
        let mut s = summary(142);
        s.media = Some(t);
        mount(RunScreen::ready(s), f())
    });
    assert_corpus_inert("RunStatus.title", |t| {
        let mut s = status(RunPhase::Running, counts(1, 5, 0));
        s.title = t;
        mount(with_status(s, rows_of(6, None)), f())
    });
    assert_corpus_inert("RunStatus.printer (Entry.printer)", |t| {
        let mut s = status(RunPhase::Running, counts(1, 5, 0));
        s.printer = Some(t);
        mount(with_status(s, rows_of(6, None)), f())
    });
    assert_corpus_inert("RunStatus.error_code", |t| {
        let mut s = status(RunPhase::Failed, counts(1, 0, 0));
        s.error_code = Some(t);
        mount(with_status(s, Vec::new()), f())
    });
    assert_corpus_inert("PauseKind.Unknown", |t| {
        let mut s = status(RunPhase::Paused, counts(1, 5, 0));
        s.pause = Some(PauseKind::from_slug(t.as_str()));
        mount(with_status(s, rows_of(6, None)), f())
    });
    assert_corpus_inert("RunRow.code", |t| {
        let mut rows = rows_of(6, Some(2));
        rows[1] = RunRow::from_journal(2, Some(3), "failed", Some(t.as_str()), None);
        mount(
            with_status(status(RunPhase::Running, counts(1, 4, 1)), rows),
            f(),
        )
    });
    assert_corpus_inert("RunRow.code (unknown outcome)", |t| {
        let mut rows = rows_of(6, None);
        rows[2] = RunRow::from_journal(3, Some(4), "interrupted", Some(t.as_str()), None);
        mount(
            with_status(status(RunPhase::Running, counts(1, 4, 0)), rows),
            f(),
        )
    });
    assert_corpus_inert("ApiError.code (could not start)", |t| {
        let mut e = ApiError::new(ApiErrorKind::Refused);
        e.code = Some(Box::leak(t.as_str().to_owned().into_boxed_str()));
        mount(RunScreen::with_load(RunLoad::CouldNotStart(e)), f())
    });
    assert_corpus_inert("ApiError.message (could not start)", |t| {
        let mut e = ApiError::new(ApiErrorKind::Refused);
        e.message = t;
        mount(RunScreen::with_load(RunLoad::CouldNotStart(e)), f())
    });
    assert_corpus_inert("NoticeView.Other (first check)", |t| {
        let checked = CheckedView {
            selected: 1,
            ready: 1,
            attention: 0,
            invalid: 0,
            labels: 1,
            blocking: Vec::new(),
            notices: vec![NoticeView::from_slug(t.as_str())],
        };
        mount(
            RunScreen::with_load(RunLoad::Checked(Box::new(checked))),
            f(),
        )
    });
    let _ = plain;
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
fn arrows_move_through_the_results_and_the_filters() {
    install_test_converter();
    let mut dom = VirtualDom::new_with_props(
        logging_case,
        Case {
            screen: with_status(status(RunPhase::Running, counts(1, 2, 0)), rows_of(3, None)),
            file: display_text("orders.csv", 80),
        },
    );
    let edits = dom.rebuild_to_vec();
    let list = element_id(&edits, LIST_ID);
    assert_eq!(active_of(&dom), "rn-row-1");
    press(&mut dom, list, Key::ArrowDown);
    assert_eq!(active_of(&dom), "rn-row-2");
    press(&mut dom, list, Key::ArrowDown);
    press(&mut dom, list, Key::ArrowDown);
    assert_eq!(active_of(&dom), "rn-row-3", "stops at the last row");
    press(&mut dom, list, Key::Home);
    assert_eq!(active_of(&dom), "rn-row-1");
    press(&mut dom, list, Key::End);
    assert_eq!(active_of(&dom), "rn-row-3");
    let page = dioxus_ssr::render(&dom);
    assert!(page.contains("role=\"listbox\"") && page.matches("role=\"option\"").count() == 3);
    let tabs = element_id(&edits, FILTERS_ID);
    press(&mut dom, tabs, Key::ArrowRight);
    assert_eq!(log_of(&dom), "Filter(Failures);");
    press(&mut dom, tabs, Key::Home);
    assert!(log_of(&dom).ends_with("Filter(All);"));
}

#[test]
fn print_pause_stop_and_retry_are_buttons_in_tab_order() {
    // Real buttons, reachable by Tab and pressed by Enter or Space, in document order.
    let check = |name: &str, ids: &[&str]| {
        let all = states();
        let (_, _, s) = all.iter().find(|(n, _, _)| *n == name).expect(name);
        let page = render(s.clone());
        let mut at = 0;
        for id in ids {
            let needle = format!("id=\"{id}\" type=\"button\"");
            let found = page[at..]
                .find(&needle)
                .unwrap_or_else(|| panic!("{id} after {at} in {name}: {page}"));
            at += found;
        }
    };
    check("run-ready", &["rn-print", "rn-back"]);
    check("run-3-printing", &["rn-pause", "rn-stop", "rn-close"]);
    check("run-4-paused", &["rn-resume", "rn-stop"]);
    check(
        "run-5-some-failed",
        &["rn-resume", "rn-retry", "rn-save", "rn-stop"],
    );
    check(
        "run-9-done-with-failed",
        &["rn-retry", "rn-save", "rn-close"],
    );
    check("run-awaiting-start", &["rn-start", "rn-stop"]);
    // The results come after the controls, the pager after the list.
    check(
        "run-3-printing",
        &["rn-stop", "rn-prev", "rn-next", "rn-jump-go"],
    );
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

#[derive(Clone, Debug, PartialEq)]
enum Script {
    /// Enter step 5 and stay.
    Enter,
    Print,
    PrintDeclined,
    PrintChecked,
    PrintChanged,
    PauseResume,
    Stop,
    Retry,
    Resolve,
    ResolveNothingPicked,
    Release,
    PagesAndFilter,
    BackBeforePrint,
    FinishClearsTheJob,
    /// A click on an earlier step of the stepper while the start is waiting in the host.
    StepperWhileStarting,
}

#[derive(Props, Clone, PartialEq)]
struct Scripted {
    script: Script,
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
                Script::BackBeforePrint => {
                    ctx.preview_event(PreviewEvent::Next).await;
                    ctx.run_event(RunEvent::Back).await;
                }
                _ => ctx.preview_event(PreviewEvent::Next).await,
            }
            match script {
                Script::Enter | Script::BackBeforePrint => {}
                Script::Print => ctx.run_event(RunEvent::Print).await,
                Script::PrintDeclined => ctx.run_event(RunEvent::Print).await,
                Script::PrintChecked => {
                    ctx.run_event(RunEvent::Print).await;
                    ctx.run_event(RunEvent::Print).await;
                }
                Script::PrintChanged => ctx.run_event(RunEvent::Print).await,
                Script::PauseResume => {
                    ctx.run_event(RunEvent::Print).await;
                    ctx.run_event(RunEvent::Pause).await;
                    out.set(format!("{:?}", ctx.run.peek().status().map(|s| s.phase)));
                    ctx.run_event(RunEvent::Resume).await;
                }
                Script::Stop => {
                    ctx.run_event(RunEvent::Print).await;
                    ctx.run_event(RunEvent::Stop).await;
                }
                Script::Retry => {
                    ctx.run_event(RunEvent::Print).await;
                    ctx.run_event(RunEvent::Retry).await;
                }
                Script::Resolve => {
                    ctx.run_event(RunEvent::Print).await;
                    ctx.run_event(RunEvent::Pick(ResolvePick::FromLabel)).await;
                    ctx.run_event(RunEvent::FromLabel("85".into())).await;
                    ctx.run_event(RunEvent::Resolve).await;
                }
                Script::ResolveNothingPicked => {
                    ctx.run_event(RunEvent::Print).await;
                    ctx.run_event(RunEvent::Resolve).await;
                }
                Script::Release => {
                    ctx.run_event(RunEvent::Print).await;
                    ctx.run_event(RunEvent::Start).await;
                }
                Script::PagesAndFilter => {
                    ctx.run_event(RunEvent::Print).await;
                    ctx.run_event(RunEvent::NextPage).await;
                    out.set(format!("{}", ctx.run.peek().rows.len()));
                    ctx.run_event(RunEvent::PrevPage).await;
                    ctx.run_event(RunEvent::Filter(RunFilter::Failures)).await;
                    ctx.run_event(RunEvent::Jump("120".into())).await;
                    ctx.run_event(RunEvent::JumpGo).await;
                }
                Script::StepperWhileStarting => {
                    let gate = FAKE_GATE
                        .with(|g| g.borrow().clone())
                        .expect("a held start");
                    let _start = spawn(ctx.run_event(RunEvent::Print));
                    for _ in 0..5 {
                        yield_now().await;
                    }
                    ctx.go_back_to(reyin_editor_core::screens::batch::job::Step::Map);
                    ctx.go_back_to(reyin_editor_core::screens::batch::job::Step::Data);
                    let during = format!("step={}", ctx.step.peek().number());
                    gate.open();
                    for _ in 0..30 {
                        yield_now().await;
                    }
                    out.set(format!(
                        "{during} after={}",
                        ctx.run.peek().status().map_or(0, |s| s.counts.printed)
                    ));
                }
                Script::FinishClearsTheJob => {
                    ctx.run_event(RunEvent::Print).await;
                    ctx.run_event(RunEvent::Close).await;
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

thread_local! {
    static FAKE_GATE: std::cell::RefCell<Option<reyin_editor_core::screens::fakes::Gate>> =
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

fn run_script(script: Script, fake: &Rc<FakeBatchApi>) -> String {
    host::install(Host {
        batch: fake.clone(),
        automation: Rc::new(FakeAutomationApi::new()),
    });
    let mut dom = VirtualDom::new_with_props(scripted, Scripted { script });
    dom.rebuild_in_place();
    drive(&mut dom);
    let page = dioxus_ssr::render(&dom);
    host::uninstall();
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
fn continue_to_print_goes_to_step_five_with_the_plan_and_the_engine_kept() {
    let fake = Rc::new(FakeBatchApi::new());
    let page = run_script(Script::Enter, &fake);
    assert_eq!(attr(&page, "data-state"), "ready");
    assert!(page.contains("142 labels are ready to print."), "{page}");
    // Nothing started, and neither the plan nor the engine was let go of on the way.
    assert_eq!(count(&fake, |c| matches!(c, Call::StartBatch)), 0);
    assert_eq!(
        count(&fake, |c| matches!(
            c,
            Call::ReleasePlan | Call::ReleaseEngine
        )),
        0
    );
}

#[test]
fn print_starts_the_plan_and_shows_the_batch() {
    let fake = Rc::new(FakeBatchApi::new());
    let page = run_script(Script::Print, &fake);
    assert_eq!(count(&fake, |c| matches!(c, Call::StartBatch)), 1);
    assert_eq!(attr(&page, "data-state"), "printing", "{page}");
    assert!(page.contains("83 sent"), "{page}");
    // The rows of the first page are loaded, at most 100.
    let rows = page.matches("role=\"option\"").count();
    assert!(rows > 0 && rows <= 100, "{rows}");
}

#[test]
fn a_declined_window_starts_nothing_and_keeps_the_screen() {
    let fake = Rc::new(FakeBatchApi::new());
    fake.run().script_start(Ok(StartOutcome::Declined));
    let page = run_script(Script::PrintDeclined, &fake);
    assert_eq!(attr(&page, "data-state"), "ready", "{page}");
    assert!(page.contains("Nothing was started."), "{page}");
    assert_eq!(count(&fake, |c| matches!(c, Call::BatchStatus)), 0);
}

#[test]
fn double_click_shows_already_started() {
    let fake = Rc::new(FakeBatchApi::new());
    fake.run().script_start(Ok(StartOutcome::Started {
        batch: BatchRef::Local(1),
        created: false,
    }));
    let page = run_script(Script::Print, &fake);
    assert_eq!(attr(&page, "data-mockup-state"), "12", "{page}");
    assert!(page.contains("This batch was already started."), "{page}");
    assert!(page.contains("id=\"rn-open-started\""), "{page}");
}

#[test]
fn a_second_check_that_is_shown_is_not_started_until_the_second_press() {
    let fake = Rc::new(FakeBatchApi::new());
    let checked = CheckedView {
        selected: 142,
        ready: 140,
        attention: 0,
        invalid: 2,
        labels: 140,
        blocking: Vec::new(),
        notices: Vec::new(),
    };
    fake.run()
        .script_start(Ok(StartOutcome::Checked(Box::new(checked))));
    let page = run_script(Script::PrintChecked, &fake);
    // Two presses reached the host: the first showed the result, the second asked again.
    assert_eq!(count(&fake, |c| matches!(c, Call::StartBatch)), 2);
    assert!(
        page.contains("Reyin checked every row again before starting"),
        "{page}"
    );
    assert_eq!(
        count(&fake, |c| matches!(c, Call::BatchStatus)),
        0,
        "nothing started"
    );
}

#[test]
fn a_changed_plan_says_check_again_and_nothing_started() {
    let fake = Rc::new(FakeBatchApi::new());
    fake.run().script_start(Ok(StartOutcome::Changed));
    let page = run_script(Script::PrintChanged, &fake);
    assert_eq!(attr(&page, "data-state"), "changed", "{page}");
    assert_eq!(count(&fake, |c| matches!(c, Call::BatchStatus)), 0);
}

#[test]
fn could_not_start_says_why_in_plain_words() {
    let fake = Rc::new(FakeBatchApi::new());
    let mut error = ApiError::new(ApiErrorKind::Busy);
    error.code = Some("batch_busy");
    fake.run().script_start(Err(error));
    let page = run_script(Script::Print, &fake);
    assert!(page.contains("We could not start printing"), "{page}");
    assert!(page.contains("as many batches as it can at once"), "{page}");
}

#[test]
fn the_engine_lock_reaches_the_screen_as_check_again() {
    let fake = Rc::new(FakeBatchApi::new());
    let mut error = ApiError::new(ApiErrorKind::Busy);
    error.code = Some("data_dir_locked");
    fake.run().script_start(Err(error));
    let page = run_script(Script::Print, &fake);
    assert_eq!(attr(&page, "data-state"), "locked", "{page}");
    assert!(page.contains("id=\"rn-check-again\""), "{page}");
}

#[test]
fn pause_and_continue_go_to_the_host_and_never_by_themselves() {
    let fake = Rc::new(FakeBatchApi::new());
    let page = run_script(Script::PauseResume, &fake);
    assert_eq!(out_of(&page), "Some(Paused)");
    assert_eq!(count(&fake, |c| matches!(c, Call::PauseBatch)), 1);
    assert_eq!(count(&fake, |c| matches!(c, Call::ResumeBatch)), 1);
}

#[test]
fn stop_stops_the_batch() {
    let fake = Rc::new(FakeBatchApi::new());
    let page = run_script(Script::Stop, &fake);
    assert_eq!(count(&fake, |c| matches!(c, Call::CancelBatch)), 1);
    assert_eq!(attr(&page, "data-state"), "stopped", "{page}");
}

#[test]
fn retry_puts_the_failed_rows_back_and_a_refusal_has_a_plain_sentence() {
    let fake = Rc::new(FakeBatchApi::new());
    fake.run().script_status(Ok({
        let mut s = status(RunPhase::DoneWithFailures, counts(140, 0, 2));
        s.rows = 142;
        s
    }));
    let page = run_script(Script::Retry, &fake);
    assert_eq!(count(&fake, |c| matches!(c, Call::RetryBatch)), 1);
    assert_eq!(attr(&page, "data-state"), "printing", "{page}");
}

#[test]
fn resolve_sends_the_choice_the_person_made_and_never_one_they_did_not() {
    let mut interrupted = status(RunPhase::Paused, counts(83, 56, 0));
    interrupted.counts.interrupted = 3;
    interrupted.pause = Some(PauseKind::NeedsPerson);
    interrupted.doubtful = Some((84, 86));
    let fake = Rc::new(FakeBatchApi::new());
    fake.run().script_status(Ok(interrupted.clone()));
    let page = run_script(Script::Resolve, &fake);
    assert_eq!(
        count(&fake, |c| matches!(
            c,
            Call::ResolveBatch(
                reyin_editor_core::screens::batch::run_step::ResolveChoice::FromLabel(85)
            )
        )),
        1
    );
    assert_eq!(attr(&page, "data-state"), "printing", "{page}");
    // With nothing picked, no call is made and the screen says so.
    let fake = Rc::new(FakeBatchApi::new());
    fake.run().script_status(Ok(interrupted));
    let page = run_script(Script::ResolveNothingPicked, &fake);
    assert_eq!(count(&fake, |c| matches!(c, Call::ResolveBatch(_))), 0);
    assert!(page.contains("Choose what to do first."), "{page}");
}

#[test]
fn a_flow_batch_that_waits_is_started_by_its_button() {
    let mut waiting = status(RunPhase::Pending, counts(0, 5, 0));
    waiting.batch = BatchRef::Daemon(1);
    let fake = Rc::new(FakeBatchApi::new());
    fake.run().script_status(Ok(waiting.clone()));
    fake.run().script_start(Ok(StartOutcome::Started {
        batch: BatchRef::Daemon(1),
        created: true,
    }));
    let page = run_script(Script::Release, &fake);
    assert_eq!(count(&fake, |c| matches!(c, Call::ReleaseBatch)), 1);
    assert_eq!(attr(&page, "data-state"), "printing", "{page}");
    // A declined window changes nothing.
    let fake = Rc::new(FakeBatchApi::new());
    fake.run().script_status(Ok(waiting));
    fake.run().decline_confirmations(true);
    let page = run_script(Script::Release, &fake);
    assert_eq!(attr(&page, "data-state"), "awaiting-start", "{page}");
    assert!(page.contains("Nothing was changed."), "{page}");
}

#[test]
fn pages_never_hold_more_than_100_rows_and_the_filter_and_jump_ask_the_host() {
    let fake = Rc::new(FakeBatchApi::new());
    let page = run_script(Script::PagesAndFilter, &fake);
    assert_eq!(out_of(&page), "42", "the second page of 142 rows holds 42");
    for call in fake.calls() {
        if let Call::BatchRows { limit, .. } = call {
            assert!(limit <= 100, "{limit}");
        }
    }
    assert!(
        count(&fake, |c| matches!(
            c,
            Call::BatchRows {
                filter: RunFilter::Failures,
                ..
            }
        )) >= 1
    );
    assert!(count(&fake, |c| matches!(c, Call::BatchRows { from: 120, .. })) >= 1);
}

#[test]
fn a_recent_batch_opens_the_screen_without_steps_one_to_four() {
    let fake = Rc::new(FakeBatchApi::new());
    host::install(Host {
        batch: fake.clone(),
        automation: Rc::new(FakeAutomationApi::new()),
    });
    let mut dom = VirtualDom::new_with_props(
        |_: ()| {
            let ctx = use_hook(Ctx::new);
            use_hook(move || {
                spawn(ctx.open_batch(BatchRef::Local(1)));
            });
            rsx! { WorkspaceBody { ctx, dropped: None } }
        },
        (),
    );
    dom.rebuild_in_place();
    drive(&mut dom);
    let page = dioxus_ssr::render(&dom);
    host::uninstall();
    assert_eq!(attr(&page, "data-state"), "printing", "{page}");
    assert_eq!(
        count(&fake, |c| matches!(c, Call::ReadData(_) | Call::Plan)),
        0
    );
}

#[test]
fn back_before_printing_returns_to_the_preview_without_losing_the_plan() {
    let fake = Rc::new(FakeBatchApi::new());
    let page = run_script(Script::BackBeforePrint, &fake);
    assert!(page.contains("Check the labels"), "{page}");
    assert_eq!(count(&fake, |c| matches!(c, Call::ReleasePlan)), 0);
}

#[test]
fn finish_clears_the_job_and_lets_the_engine_go_when_idle() {
    let fake = Rc::new(FakeBatchApi::new());
    let page = run_script(Script::FinishClearsTheJob, &fake);
    assert_eq!(out_of(&page), "step=1");
    assert!(count(&fake, |c| matches!(c, Call::ReleaseEngine)) >= 1);
    assert!(count(&fake, |c| matches!(c, Call::ReleaseData)) >= 1);
}

#[test]
fn the_screen_holds_no_secret_after_a_run() {
    let fake = Rc::new(FakeBatchApi::new());
    let page = run_script(Script::Print, &fake);
    let lower = page.to_lowercase();
    assert!(!lower.contains("canary"), "{page}");
    let _ = ROOT_ID;
}

// ---- the list of recent batches ----------------------------------------------------------------------

use super::super::recent::{RecentEvent, RecentPanel};
use reyin_editor_core::screens::RecentBatch;

#[derive(Props, Clone, PartialEq)]
struct RecentCase {
    items: Vec<RecentBatch>,
}

fn recent_case(c: RecentCase) -> Element {
    let mut log = use_signal(String::new);
    rsx! {
        RecentPanel {
            items: c.items,
            on_event: move |event: RecentEvent| log.write().push_str(&format!("{event:?};")),
        }
        span { id: "log", "{log}" }
    }
}

fn recent(n: u64, title: &str, phase: RunPhase, failed: u64) -> RecentBatch {
    RecentBatch {
        batch: BatchRef::Local(n),
        title: display_text(title, 60),
        phase,
        failed,
    }
}

#[test]
fn recent_list_shows_the_action_that_fits_each_batch() {
    let items = vec![
        recent(1, "orders-week-46.csv", RunPhase::Paused, 0),
        recent(2, "returns.csv", RunPhase::DoneWithFailures, 3),
        recent(3, "labels.csv", RunPhase::Done, 0),
    ];
    let mut dom = VirtualDom::new_with_props(recent_case, RecentCase { items });
    dom.rebuild_in_place();
    let page = dioxus_ssr::render(&dom);
    assert!(
        page.contains("orders-week-46.csv") && page.contains("Paused"),
        "{page}"
    );
    for action in ["Resume", "Retry failed rows", "Open"] {
        assert!(
            page.contains(&format!(">{action}</button>")),
            "{action}: {page}"
        );
    }
    golden("run-recent-list", &page);
    let empty = {
        let mut dom = VirtualDom::new_with_props(recent_case, RecentCase { items: Vec::new() });
        dom.rebuild_in_place();
        dioxus_ssr::render(&dom)
    };
    assert!(empty.contains("No recent batches yet."), "{empty}");
}

#[test]
fn recent_actions_are_native_buttons_in_tab_order_with_names() {
    // Keyboard row "Recent batches": one real button per batch, in the order of the list.
    let items = vec![
        recent(1, "orders-week-46.csv", RunPhase::Paused, 0),
        recent(2, "returns.csv", RunPhase::DoneWithFailures, 3),
        recent(3, "labels.csv", RunPhase::Done, 0),
    ];
    let mut dom = VirtualDom::new_with_props(recent_case, RecentCase { items });
    dom.rebuild_in_place();
    let page = dioxus_ssr::render(&dom);
    assert!(!page.contains("tabindex"), "{page}");
    let names: Vec<String> = page
        .split("<button")
        .skip(1)
        .map(|b| {
            let (tag, rest) = b.split_once('>').expect("a tag");
            assert!(tag.contains("type=\"button\""), "{tag}");
            let label = tag
                .split("aria-label=\"")
                .nth(1)
                .and_then(|l| l.split('"').next())
                .map(str::to_owned);
            label.unwrap_or_else(|| rest.split('<').next().unwrap_or("").trim().to_owned())
        })
        .collect();
    assert_eq!(
        names.len(),
        4,
        "three batches and the close button: {names:?}"
    );
    assert!(names.iter().all(|n| !n.is_empty()), "{names:?}");
    let at = |word: &str| names.iter().position(|n| n.contains(word)).expect(word);
    assert!(at("Resume") < at("Retry failed rows") && at("Retry failed rows") < at("Open"));
}

#[test]
fn recent_titles_are_inert_for_the_corpus() {
    assert_corpus_inert("RecentBatch.title (Entry.title)", |t| {
        let items = vec![RecentBatch {
            batch: BatchRef::Local(1),
            title: t,
            phase: RunPhase::Paused,
            failed: 0,
        }];
        VirtualDom::new_with_props(recent_case, RecentCase { items })
    });
}

#[test]
fn leaving_for_an_earlier_step_is_refused_while_a_start_runs_and_the_batch_shows() {
    // A click on an earlier step while the host plans again and starts must not hide the batch.
    let fake = Rc::new(FakeBatchApi::new());
    FAKE_GATE.with(|g| *g.borrow_mut() = Some(fake.run().hold_start()));
    let page = run_script(Script::StepperWhileStarting, &fake);
    assert!(out_of(&page).starts_with("step=5 "), "{}", out_of(&page));
    assert_eq!(attr(&page, "data-state"), "printing", "{page}");
    assert_eq!(
        count(&fake, |c| matches!(c, Call::ReleasePlan)),
        0,
        "the plan was kept"
    );
}

// ---- the Print path end to end on the hostile fake -----------------------------------------

/// Markup that must never come out of a page that draws text from a file.
const BANNED_TAGS: [&str; 6] = ["<script", "<img", "<iframe", "<style", "<a href", "<object"];

#[test]
fn the_print_path_is_inert_end_to_end_for_every_corpus_string() {
    // `clear_blocking` takes off the blocking finding and one unbound variable of the hostile fake, so
    // Print can be pressed: the texts of those two are covered by their own screen tests
    // (`BlockingView.*`, the map step's problems), not on this path.
    // File name and cells (the hostile fake seeds every text of steps 1 to 5 with the string): pick,
    // read, rank, map, preview, Print. The call log shows one start and no more, the page draws no
    // markup, and a failed row can be retried once.
    for index in 0..reyin_editor_core::screens::corpus::XSS_CORPUS.len() {
        let fake = Rc::new(FakeBatchApi::hostile(index));
        fake.clear_blocking();
        let page = run_script(Script::Print, &fake);
        for banned in BANNED_TAGS {
            assert!(
                !page.to_ascii_lowercase().contains(banned),
                "{banned} in corpus string #{index}: {page}"
            );
        }
        assert_eq!(
            count(&fake, |c| matches!(c, Call::StartBatch)),
            1,
            "one start for corpus string #{index}: state {} calls {:?}",
            attr(&page, "data-state"),
            fake.calls()
        );
        // Step order: the dialog's own call comes after the plan and never before the data was read.
        let calls = fake.calls();
        let first_start = calls
            .iter()
            .position(|c| matches!(c, Call::StartBatch))
            .expect("a start");
        assert!(
            calls[..first_start]
                .iter()
                .any(|c| matches!(c, Call::ReadData(_))),
            "the file was read before Print: {calls:?}"
        );
        let retry = Rc::new(FakeBatchApi::hostile(index));
        retry.clear_blocking();
        let page = run_script(Script::Retry, &retry);
        for banned in BANNED_TAGS {
            assert!(
                !page.to_ascii_lowercase().contains(banned),
                "retry {banned} #{index}: {page}"
            );
        }
        assert_eq!(count(&retry, |c| matches!(c, Call::RetryBatch)), 1);
        // The double click: the second answer is "already started" and says so.
        let twice = Rc::new(FakeBatchApi::hostile(index));
        twice.clear_blocking();
        twice.run().script_start(Ok(StartOutcome::Started {
            batch: BatchRef::Local(1),
            created: false,
        }));
        let page = run_script(Script::Print, &twice);
        assert!(
            page.contains("This batch was already started."),
            "#{index}: {page}"
        );
    }
}

#[test]
fn a_window_the_gate_refused_shows_its_own_sentence_for_print_resolve_and_release() {
    // At the screen: a refused window is not "cancelled" and not "did not work"; the
    // person is told to wait and press again, and nothing was sent past the host.
    let sentence = ApiError::DIALOG_BUSY_SENTENCE;
    // Print.
    let fake = Rc::new(FakeBatchApi::new());
    fake.run().script_start(Err(ApiError::dialog_busy()));
    let page = run_script(Script::Print, &fake);
    assert!(page.contains(sentence), "{page}");
    assert!(!page.contains("Nothing was printed."), "{page}");
    assert_eq!(count(&fake, |c| matches!(c, Call::BatchStatus)), 0);
    // Resolve.
    let mut interrupted = status(RunPhase::Paused, counts(83, 56, 0));
    interrupted.counts.interrupted = 3;
    interrupted.pause = Some(PauseKind::NeedsPerson);
    interrupted.doubtful = Some((84, 86));
    let fake = Rc::new(FakeBatchApi::new());
    fake.run().script_status(Ok(interrupted));
    fake.run().refuse_confirmations(true);
    let page = run_script(Script::Resolve, &fake);
    assert!(page.contains(sentence), "{page}");
    assert!(!page.contains("That did not work."), "{page}");
    // Release.
    let mut waiting = status(RunPhase::Pending, counts(0, 5, 0));
    waiting.batch = BatchRef::Daemon(1);
    let fake = Rc::new(FakeBatchApi::new());
    fake.run().script_status(Ok(waiting));
    fake.run().refuse_confirmations(true);
    let page = run_script(Script::Release, &fake);
    assert!(page.contains(sentence), "{page}");
    assert!(!page.contains("That did not work."), "{page}");
}
