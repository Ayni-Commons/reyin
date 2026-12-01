//! Tests of the Run history screen: every state it can reach has a golden HTML, every
//! text field of the service goes through the XSS corpus, nothing on the screen can answer, repeat or
//! start a live run, the keyboard paths work, and the state-holding layer turns actions into reads on
//! the fake daemon. One golden per state (the DOM does not differ between the light and dark
//! themes); regenerate with `REYIN_BLESS=1`.

use super::{ChosenView, HistoryView, Sig, handle, history_element, read_all, refresh_loop};
use crate::corpus_harness::assert_corpus_inert;
use crate::inspector_tests::{element_id, form_event, install_test_converter, key_event};
use dioxus::dioxus_core::Mutations;
use dioxus::prelude::*;
use reyin_editor_core::screens::automation::history::{
    Awaiting, BatchRow, HistoryCall, RUN_MEMORY_CAP, RunDetail, RunId, RunParts, RunRow, RunStart,
    StepRow,
};
use reyin_editor_core::screens::automation::history_model::{
    DRY_MAX_WATCHES, DryPhase, FlowChoice, HistoryAction, HistoryModel, HistoryState,
};
use reyin_editor_core::screens::automation::hub::{FlowId, FlowRow, RunState};
use reyin_editor_core::screens::fakes::FakeAutomationApi;
use reyin_editor_core::screens::{
    ApiError, ApiErrorKind, AutomationApi, Cursor, Page, PageRequest,
};
use std::path::PathBuf;
use std::rc::Rc;

// ---- fixtures -----------------------------------------------------------------------------------

const HOSTILE: &str = "<img src=x onerror=alert(1)> Order & \"quotes\" 'q'";

fn flow(id: &str) -> FlowId {
    FlowId::new(id.to_owned())
}

fn run_id(id: &str) -> RunId {
    RunId::new(id.to_owned())
}

fn flows() -> Vec<FlowRow> {
    vec![
        FlowRow::basic("orders", "Print a shipping label for each paid order", true),
        FlowRow::basic("pick", "Pick list every 15 minutes", true),
        FlowRow::basic("wholesale", "Wholesale price tags", false),
    ]
}

fn run(n: u64, state: &str, code: Option<&str>) -> RunRow {
    RunRow::from_parts(&RunParts {
        run_id: &format!("run-{n}"),
        state,
        trigger_kind: if n.is_multiple_of(2) {
            "event"
        } else {
            "manual"
        },
        started_at: Some(1_700_000_000 + n * 60),
        ended_at: (state != "running" && state != "queued").then_some(1_700_000_002 + n * 60),
        error_code: code,
        excerpt: None,
    })
}

fn every_state() -> Vec<RunRow> {
    vec![
        run(8, "queued", None),
        run(7, "running", None),
        run(6, "awaiting_confirmation", None),
        run(5, "succeeded", None),
        run(4, "failed", Some("step_failed")),
        run(3, "cancelled", None),
        run(2, "timed_out", None),
        run(1, "interrupted", None),
    ]
}

fn runs_page(rows: Vec<RunRow>, next: Option<&str>) -> Page<RunRow> {
    Page::new(
        rows,
        PageRequest::new(5_000, 5_000),
        next.map(|n| Cursor::new(n.to_owned())),
        None,
    )
}

fn detail(state: RunState) -> RunDetail {
    RunDetail::new(
        state,
        4,
        vec![
            StepRow::from_parts("print_label", "succeeded", 1, None),
            StepRow::from_parts("notify_shop", "failed", 3, Some("network")),
            StepRow::from_parts("log_it", "skipped", 0, None),
            StepRow::from_parts("later", "pending", 0, None),
        ],
        vec![
            BatchRow::from_parts("batch-2291", "completed"),
            BatchRow::from_parts("batch-2292", "completed_with_failures"),
        ],
        None,
    )
}

/// A model that has read the flows.
fn with_flows() -> HistoryModel {
    let mut m = HistoryModel::new();
    m.begin_read(true);
    let g = m.list_generation();
    m.apply_flows(
        g,
        &Page::new(flows(), PageRequest::control(100), None, None),
    );
    m
}

/// A model with `orders` chosen and its first page of runs read.
fn with_runs(rows: Vec<RunRow>, next: Option<&str>) -> HistoryModel {
    let mut m = with_flows();
    m.choose(&flow("orders"));
    let g = m.runs_generation();
    m.apply_runs_first(&flow("orders"), g, Ok(runs_page(rows, next)));
    m
}

/// A model with the run `run-{n}` open and its detail read (`None`: still reading).
fn with_open(n: u64, detail: Option<Result<RunDetail, ApiError>>) -> HistoryModel {
    let mut m = with_runs(every_state(), None);
    let id = run_id(&format!("run-{n}"));
    assert!(m.open_run(&id));
    if let Some(result) = detail {
        let g = m.open_generation();
        m.apply_detail(&id, g, result);
    }
    m
}

#[derive(Props, Clone, PartialEq)]
struct Case {
    state: HistoryState,
    flows: Vec<FlowChoice>,
    more_flows: bool,
    chosen: Option<ChosenView>,
}

fn case_of(m: &HistoryModel) -> Case {
    Case {
        state: m.state(),
        flows: m.flows().to_vec(),
        more_flows: m.next_flows().is_some(),
        chosen: m.chosen().map(|flow| ChosenView {
            flow: flow.clone(),
            runs: m.runs().cloned(),
            open: m.open().cloned(),
            dry: m.dry().clone(),
        }),
    }
}

fn view(case: Case) -> Element {
    rsx! {
        HistoryView {
            state: case.state,
            flows: case.flows,
            more_flows: case.more_flows,
            chosen: case.chosen,
            on_event: |_| {},
        }
    }
}

fn render(case: Case) -> String {
    let mut dom = VirtualDom::new_with_props(view, case);
    dom.rebuild_in_place();
    dioxus_ssr::render(&dom)
}

fn mount(case: Case) -> VirtualDom {
    VirtualDom::new_with_props(view, case)
}

// ---- goldens ------------------------------------------------------------------------------------

fn golden(label: &str, html: &str) {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden/screens")
        .join(format!("{label}.html"));
    if std::env::var_os("REYIN_BLESS").is_some() {
        std::fs::create_dir_all(path.parent().expect("dir")).expect("create golden dir");
        std::fs::write(&path, format!("{html}\n")).expect("write golden");
        return;
    }
    let want = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("missing golden {label}: {e}; run with REYIN_BLESS=1"));
    assert_eq!(format!("{html}\n"), want, "golden {label} changed");
}

/// A model that is on the dry run panel of the flow `id`, in the phase the closure leaves it in.
fn dry_of(id: &str, change: impl FnOnce(&mut HistoryModel)) -> HistoryModel {
    let mut m = with_flows();
    m.choose(&flow(id));
    let g = m.runs_generation();
    m.apply_runs_first(
        &flow(id),
        g,
        Ok(runs_page(vec![run(1, "succeeded", None)], None)),
    );
    assert!(m.open_dry());
    change(&mut m);
    m
}

/// Start a dry run of the chosen flow and hand back the count the answers are applied under.
fn start_dry(m: &mut HistoryModel, sample: &str) -> u64 {
    m.edit_sample(sample);
    let request = m.submit_dry().expect("a request");
    let g = request.generation;
    m.apply_dry_start(
        g,
        Ok(RunStart {
            run: run_id("dry-1"),
            state: RunState::Queued,
            seq: 1,
        }),
    );
    g
}

fn cases() -> Vec<(&'static str, Case)> {
    let mut out: Vec<(&'static str, Case)> = Vec::new();
    let mut add = |label: &'static str, m: &HistoryModel| out.push((label, case_of(m)));

    // The chooser.
    add("loading", &HistoryModel::new());
    let mut empty = HistoryModel::new();
    empty.begin_read(true);
    let g = empty.list_generation();
    empty.apply_flows(g, &Page::new(vec![], PageRequest::control(100), None, None));
    add("empty", &empty);
    let mut first_error = HistoryModel::new();
    first_error.begin_read(true);
    let g = first_error.list_generation();
    first_error.fail(g, &ApiError::new(ApiErrorKind::Limit));
    add("error-first-read", &first_error);
    let mut rows_kept = with_flows();
    rows_kept.fail(
        rows_kept.list_generation(),
        &ApiError::new(ApiErrorKind::Busy),
    );
    add("error-rows-kept", &rows_kept);
    let mut offline = with_flows();
    offline.fail(
        offline.list_generation(),
        &ApiError::new(ApiErrorKind::Transport),
    );
    add("offline", &offline);
    add("choose-a-flow", &with_flows());

    // The runs.
    let mut loading = with_flows();
    loading.choose(&flow("orders"));
    add("runs-loading", &loading);
    add("runs-empty", &with_runs(vec![], None));
    let mut runs_error = with_flows();
    runs_error.choose(&flow("orders"));
    let g = runs_error.runs_generation();
    runs_error.apply_runs_first(&flow("orders"), g, Err(ApiError::new(ApiErrorKind::Busy)));
    add("runs-error", &runs_error);
    add("runs-list", &with_runs(every_state(), None));
    // A service that says which runs were dry (`mode`): the chip, and no "may be a dry run" note.
    add(
        "runs-list-modes",
        &with_runs(
            vec![
                run(3, "succeeded", None).with_mode("dry"),
                run(2, "succeeded", None).with_mode("live"),
                run(1, "failed", Some("step_failed")).with_mode("live"),
            ],
            None,
        ),
    );
    add("runs-more", &with_runs(every_state(), Some("8")));
    let many: Vec<RunRow> = (0..RUN_MEMORY_CAP as u64 + 1)
        .map(|n| run(n, "succeeded", None))
        .collect();
    add("runs-capped", &with_runs(many, Some("more")));
    let mut unknown = with_runs(
        vec![
            run(4, "failed", Some("from_the_future")),
            run(3, "exploded", None),
            run(2, "failed", Some("print_count_unknown")),
            run(1, "timed_out", None),
        ],
        None,
    );
    unknown.fail(
        unknown.list_generation(),
        &ApiError::new(ApiErrorKind::Busy),
    );
    add("runs-codes", &unknown);

    // One run in detail, for each state.
    add("detail-loading", &with_open(5, None));
    add(
        "detail-error",
        &with_open(5, Some(Err(ApiError::new(ApiErrorKind::NotFound)))),
    );
    for (label, n, state) in [
        ("detail-queued", 8, RunState::Queued),
        ("detail-running", 7, RunState::Running),
        ("detail-succeeded", 5, RunState::Succeeded),
        ("detail-failed", 4, RunState::Failed),
        ("detail-cancelled", 3, RunState::Cancelled),
        ("detail-timed-out", 2, RunState::TimedOut),
        ("detail-interrupted", 1, RunState::Interrupted),
    ] {
        add(label, &with_open(n, Some(Ok(detail(state)))));
    }
    let waiting = |awaiting: Option<Awaiting>| {
        let mut d = detail(RunState::AwaitingConfirmation);
        d.awaiting = awaiting;
        with_open(6, Some(Ok(d)))
    };
    add(
        "detail-awaiting-cap",
        &waiting(Some(Awaiting::from_parts(
            "cap",
            Some("print_label"),
            Some(240),
        ))),
    );
    add(
        "detail-awaiting-cap-no-count",
        &waiting(Some(Awaiting::from_parts("cap", Some("print_batch"), None))),
    );
    add(
        "detail-awaiting-paused",
        &waiting(Some(Awaiting::from_parts("paused", None, None))),
    );
    add(
        "detail-awaiting-quarantined",
        &waiting(Some(Awaiting::from_parts("quarantined", None, None))),
    );
    add("detail-awaiting-unreported", &waiting(None));
    let mut stale = with_open(5, Some(Ok(detail(RunState::Succeeded))));
    let g = stale.open_generation();
    stale.apply_watch(&run_id("run-5"), g, Err(ApiError::new(ApiErrorKind::Busy)));
    add("detail-stale", &stale);
    let mut excerpt = with_runs(vec![], None);
    let g = excerpt.runs_generation();
    excerpt.apply_runs_first(
        &flow("orders"),
        g,
        Ok(runs_page(
            vec![RunRow::from_parts(&RunParts {
                run_id: "run-9",
                state: "succeeded",
                trigger_kind: "event",
                started_at: Some(1_700_000_000),
                ended_at: Some(1_700_000_002),
                error_code: None,
                excerpt: Some("{ \"order_number\": \"#1043\", \"status\": \"paid\" }"),
            })],
            None,
        )),
    );
    excerpt.open_run(&run_id("run-9"));
    let g = excerpt.open_generation();
    excerpt.apply_detail(&run_id("run-9"), g, Ok(detail(RunState::Succeeded)));
    add("detail-excerpt", &excerpt);

    // The service lists the newest 200 runs of a flow and no more: said when the list is that long.
    let window: Vec<RunRow> = (0..200).map(|n| run(n, "succeeded", None)).collect();
    add("runs-window", &with_runs(window, None));
    // An empty excerpt (a run with no message) draws no card.
    let mut no_card = with_runs(vec![], None);
    let g = no_card.runs_generation();
    no_card.apply_runs_first(
        &flow("orders"),
        g,
        Ok(runs_page(
            vec![RunRow::from_parts(&RunParts {
                run_id: "run-9",
                state: "succeeded",
                trigger_kind: "manual",
                started_at: Some(1_700_000_000),
                ended_at: Some(1_700_000_002),
                error_code: None,
                excerpt: Some("{}"),
            })],
            None,
        )),
    );
    no_card.open_run(&run_id("run-9"));
    let g = no_card.open_generation();
    no_card.apply_detail(&run_id("run-9"), g, Ok(detail(RunState::Succeeded)));
    add("detail-excerpt-empty", &no_card);

    // The dry run.
    add("dry-input", &dry_of("orders", |_| {}));
    add(
        "dry-input-not-json",
        &dry_of("orders", |m| {
            m.edit_sample("{oops");
            assert!(m.submit_dry().is_none());
        }),
    );
    add(
        "dry-input-too-long",
        &dry_of("orders", |m| {
            m.edit_sample(&format!("{{\"k\":\"{}\"}}", "a".repeat(20_000)));
            assert!(m.submit_dry().is_none());
        }),
    );
    add("dry-flow-off", &dry_of("wholesale", |_| {}));
    add(
        "dry-starting",
        &dry_of("orders", |m| {
            m.edit_sample("{\"order\":1}");
            m.submit_dry().expect("request");
        }),
    );
    add(
        "dry-watching",
        &dry_of("orders", |m| {
            let g = start_dry(m, "");
            m.apply_dry_watch(
                g,
                &run_id("dry-1"),
                Ok(
                    reyin_editor_core::screens::automation::history::RunWatch::Changed(detail(
                        RunState::Running,
                    )),
                ),
            );
        }),
    );
    add(
        "dry-finished",
        &dry_of("orders", |m| {
            let g = start_dry(m, "");
            m.apply_dry_watch(
                g,
                &run_id("dry-1"),
                Ok(
                    reyin_editor_core::screens::automation::history::RunWatch::Changed(detail(
                        RunState::Succeeded,
                    )),
                ),
            );
        }),
    );
    add(
        "dry-failed-run",
        &dry_of("orders", |m| {
            let g = start_dry(m, "");
            m.apply_dry_watch(
                g,
                &run_id("dry-1"),
                Ok(
                    reyin_editor_core::screens::automation::history::RunWatch::Changed(detail(
                        RunState::Failed,
                    )),
                ),
            );
        }),
    );
    add(
        "dry-stalled",
        &dry_of("orders", |m| {
            let g = start_dry(m, "");
            for _ in 0..DRY_MAX_WATCHES {
                m.apply_dry_watch(
                    g,
                    &run_id("dry-1"),
                    Ok(reyin_editor_core::screens::automation::history::RunWatch::Unchanged),
                );
            }
            assert_eq!(m.dry().phase(), DryPhase::Stalled);
        }),
    );
    add(
        "dry-not-started",
        &dry_of("orders", |m| {
            let g = m.dry_generation();
            m.edit_sample("");
            let request = m.submit_dry().expect("request");
            assert!(request.generation > g);
            m.apply_dry_start(request.generation, Err(ApiError::new(ApiErrorKind::Busy)));
        }),
    );
    add(
        "dry-not-confirmed",
        &dry_of("orders", |m| {
            let request = m.submit_dry().expect("request");
            m.apply_dry_start(
                request.generation,
                Err(ApiError::new(ApiErrorKind::UnknownOutcome)),
            );
        }),
    );
    add(
        "dry-flow-went-off",
        &dry_of("orders", |m| {
            let request = m.submit_dry().expect("request");
            m.apply_dry_start(
                request.generation,
                Err(ApiError::new(ApiErrorKind::Refused)
                    .with_code(reyin_editor_core::screens::automation::history::CODE_FLOW_OFF)),
            );
        }),
    );

    // Hostile text in every field of the service.
    let mut hostile = HistoryModel::new();
    hostile.begin_read(true);
    let g = hostile.list_generation();
    hostile.apply_flows(
        g,
        &Page::new(
            vec![FlowRow::basic("hostile", HOSTILE, true)],
            PageRequest::control(100),
            None,
            None,
        ),
    );
    hostile.choose(&flow("hostile"));
    let g = hostile.runs_generation();
    hostile.apply_runs_first(
        &flow("hostile"),
        g,
        Ok(runs_page(
            vec![RunRow::from_parts(&RunParts {
                run_id: "run-h",
                state: "awaiting_confirmation",
                trigger_kind: "event",
                started_at: Some(1_700_000_000),
                ended_at: None,
                error_code: None,
                excerpt: Some(HOSTILE),
            })],
            None,
        )),
    );
    hostile.open_run(&run_id("run-h"));
    let g = hostile.open_generation();
    hostile.apply_detail(
        &run_id("run-h"),
        g,
        Ok(RunDetail::new(
            RunState::AwaitingConfirmation,
            3,
            vec![StepRow::from_parts(HOSTILE, "failed", 2, Some(HOSTILE))],
            vec![BatchRow::from_parts(HOSTILE, HOSTILE)],
            Some(Awaiting::from_parts(HOSTILE, Some(HOSTILE), Some(5))),
        )),
    );
    add("hostile-detail", &hostile);
    out
}

#[test]
fn golden_history_states() {
    for (label, case) in cases() {
        golden(&format!("history-{label}"), &render(case));
    }
    // A golden shows the hostile text escaped, never as markup.
    let (_, hostile) = cases()
        .into_iter()
        .find(|(l, _)| *l == "hostile-detail")
        .expect("the hostile case");
    let html = render(hostile);
    assert!(
        html.contains("&#60;img src=x onerror=alert(1)&#62;"),
        "{html}"
    );
    assert!(!html.contains("<img"), "{html}");
}

fn by_label(label: &str) -> String {
    cases()
        .into_iter()
        .find(|(l, _)| *l == label)
        .map(|(_, c)| render(c))
        .expect("a case")
}

// ---- states -------------------------------------------------------------------------------------

#[test]
fn every_state_draws_its_reason_and_the_right_actions() {
    let buttons = |html: &str| html.matches("<button").count();
    let html = by_label("loading");
    assert!(html.contains("Reading your flows"), "{html}");
    assert!(!html.contains("hist-items"), "{html}");
    assert_eq!(buttons(&html), 0);
    let html = by_label("empty");
    assert!(html.contains("There is no flow yet"), "{html}");
    assert!(html.contains(">Check again</button>"), "{html}");
    let html = by_label("error-rows-kept");
    assert!(html.contains(ApiErrorKind::Busy.sentence()), "{html}");
    assert!(
        html.contains(">Try again</button>") && html.contains("Wholesale price tags"),
        "{html}"
    );
    let html = by_label("offline");
    assert!(
        html.contains("could not reach its background service"),
        "{html}"
    );
    assert!(!html.contains("hist-items"), "{html}");
    let html = by_label("choose-a-flow");
    assert!(html.contains("Choose a flow to see its runs."), "{html}");
    assert!(!html.contains("Dry run"), "{html}");
    // The runs of a flow: reading, nothing yet, an error, the list.
    assert!(by_label("runs-loading").contains("Reading the runs"));
    let html = by_label("runs-empty");
    assert!(html.contains("Nothing has run yet"), "{html}");
    assert!(html.contains(">Dry run\u{2026}</button>"), "{html}");
    let html = by_label("runs-error");
    assert!(
        html.contains(ApiErrorKind::Busy.sentence()) && html.contains(">Try again</button>"),
        "{html}"
    );
    let html = by_label("runs-list");
    for word in [
        "Waiting to start",
        "Running",
        "Waiting for you",
        "Succeeded",
        "Failed",
        "Cancelled",
        "Took too long",
        "Interrupted",
    ] {
        assert!(html.contains(word), "{word}: {html}");
    }
    assert!(
        html.contains("A step of this run failed, so it stopped."),
        "{html}"
    );
    assert!(
        html.contains("A run started by hand may be a dry run"),
        "{html}"
    );
    assert!(!html.contains("Show older runs"), "{html}");
    assert!(by_label("runs-more").contains(">Show older runs</button>"));
    let html = by_label("runs-capped");
    assert!(
        html.contains("Only the newest 1,000 runs") && !html.contains("Show older runs"),
        "{html}"
    );
    // A code and a state this version does not know show the generic sentence, never the word.
    let html = by_label("runs-codes");
    assert!(
        html.contains("for a reason this version of Reyin does not know"),
        "{html}"
    );
    assert!(
        !html.contains("from_the_future") && !html.contains("exploded"),
        "{html}"
    );
    assert!(html.contains("could not count the labels"), "{html}");
}

#[test]
fn each_run_state_has_a_detail() {
    let html = by_label("detail-succeeded");
    assert!(
        html.contains("Succeeded means the flow finished its steps"),
        "{html}"
    );
    assert!(html.contains("still shows Succeeded"), "{html}");
    assert!(
        html.contains("batch-2291") && html.contains("Finished: every label printed."),
        "{html}"
    );
    assert!(
        html.contains("Finished, but some labels did not print."),
        "{html}"
    );
    assert!(html.contains("3 tries") && html.contains("1 try"), "{html}");
    assert!(
        html.contains("Reyin could not reach the web service."),
        "{html}"
    );
    assert!(
        html.contains("The step did not run.")
            && html.contains("The run has not reached this step."),
        "{html}"
    );
    assert!(
        !html.contains("hist-problem"),
        "a good run has no problem line: {html}"
    );
    let html = by_label("detail-failed");
    assert!(
        html.contains("A step of this run failed, so it stopped."),
        "{html}"
    );
    assert!(html.contains("hist-problem"), "{html}");
    for (label, text) in [
        ("detail-queued", "waiting for a free place"),
        ("detail-running", "working through its steps now"),
        ("detail-cancelled", "was cancelled before it finished"),
        ("detail-timed-out", "took longer than the flow allows"),
        ("detail-interrupted", "It will not continue by itself"),
    ] {
        assert!(by_label(label).contains(text), "{label}");
    }
    assert!(
        by_label("detail-timed-out").contains("took too long"),
        "a timed out run explains itself"
    );
    assert!(by_label("detail-loading").contains("Reading the steps"));
    let html = by_label("detail-error");
    assert!(
        html.contains(ApiErrorKind::NotFound.sentence()) && html.contains(">Try again</button>"),
        "{html}"
    );
    assert!(by_label("detail-stale").contains("The latest read failed"));
    // What a waiting run waits for: facts, and no button that answers.
    let html = by_label("detail-awaiting-cap");
    assert!(
        html.contains("went over a print limit")
            && html.contains("That step would print 240 labels."),
        "{html}"
    );
    assert!(html.contains("Held at step"), "{html}");
    let html = by_label("detail-awaiting-cap-no-count");
    assert!(html.contains("does not report how many labels"), "{html}");
    assert!(by_label("detail-awaiting-paused").contains("Automation is paused"));
    assert!(by_label("detail-awaiting-quarantined").contains("is quarantined"));
    let html = by_label("detail-awaiting-unreported");
    assert!(
        html.contains("waiting for a decision from you") && !html.contains("hist-awaiting"),
        "{html}"
    );
    let html = by_label("detail-excerpt");
    assert!(
        html.contains("#1043") && html.contains("Shape of the message"),
        "{html}"
    );
    assert!(
        html.contains("Values are hidden except at the fields the flow keeps"),
        "{html}"
    );
    assert!(
        !html.contains("off by default") && !html.contains("opt-in"),
        "{html}"
    );
    // The answers of a run that waits or was interrupted are buttons; which ones follows
    // why the run waits, and no line names a terminal command any more.
    let html = by_label("detail-awaiting-cap");
    assert!(
        html.contains("Print this run")
            && html.contains("Reject this run")
            && !html.contains("Try the step again"),
        "{html}"
    );
    let html = by_label("detail-awaiting-cap-no-count");
    assert!(html.contains("Print this run"), "{html}");
    // A pause or a quarantine hold: the service refuses an answer first, so only Reject is offered.
    let html = by_label("detail-awaiting-paused");
    assert!(
        html.contains("Reject this run")
            && !html.contains("Print this run")
            && html.contains("paused"),
        "{html}"
    );
    let html = by_label("detail-awaiting-quarantined");
    assert!(
        html.contains("Reject this run")
            && !html.contains("Print this run")
            && html.contains("quarantined"),
        "{html}"
    );
    let html = by_label("detail-awaiting-unreported");
    assert!(
        !html.contains("Print this run") && !html.contains("Reject this run"),
        "{html}"
    );
    let html = by_label("detail-interrupted");
    assert!(
        html.contains("Try the step again")
            && html.contains("Stop this run")
            && !html.contains("Print this run"),
        "{html}"
    );
    for label in [
        "detail-succeeded",
        "detail-failed",
        "detail-running",
        "detail-cancelled",
    ] {
        let html = by_label(label);
        assert!(!html.contains("reyin flow"), "{label}: {html}");
        assert!(
            !html.contains("Print this run") && !html.contains("Try the step again"),
            "{label}: {html}"
        );
    }
    // A run with no excerpt shows no excerpt block.
    assert!(!by_label("detail-succeeded").contains("Shape of the message"));
    // An excerpt that says nothing (`{}`) draws no card.
    let html = by_label("detail-excerpt-empty");
    assert!(
        !html.contains("Shape of the message") && !html.contains("hist-excerpt"),
        "{html}"
    );
    // A flow whose list is as long as the service lists it says so; a shorter one does not.
    let html = by_label("runs-window");
    assert!(html.contains("Showing the newest 200 runs"), "{html}");
    assert!(!by_label("runs-list").contains("Showing the newest 200 runs"));
    assert!(!by_label("runs-more").contains("Showing the newest 200 runs"));
}

#[test]
fn the_dry_run_panel_has_its_states() {
    let html = by_label("dry-input");
    assert!(
        html.contains("<textarea") && html.contains("Run the dry run"),
        "{html}"
    );
    assert!(
        html.contains("without printing or sending anything"),
        "{html}"
    );
    assert!(html.contains("16 KiB"), "{html}");
    assert!(by_label("dry-input-not-json").contains("not valid JSON"));
    assert!(by_label("dry-input-too-long").contains("longer than 16 KiB"));
    // A flow that is off shows its reason and no field.
    let html = by_label("dry-flow-off");
    assert!(
        html.contains("switched off") && !html.contains("<textarea"),
        "{html}"
    );
    assert!(
        !html.contains("Run the dry run") && !html.contains("Try again"),
        "{html}"
    );
    assert!(by_label("dry-starting").contains("Starting the dry run"));
    let html = by_label("dry-watching");
    assert!(
        html.contains("Running\u{2026}") && html.contains("print_label"),
        "{html}"
    );
    assert!(
        !html.contains("Nothing was printed or sent"),
        "only a finished run says so: {html}"
    );
    let html = by_label("dry-finished");
    assert!(html.contains("Nothing was printed or sent."), "{html}");
    assert!(
        html.contains("not what it would have printed or sent"),
        "{html}"
    );
    assert!(html.contains("Try another sample"), "{html}");
    assert!(by_label("dry-failed-run").contains("Nothing was printed or sent."));
    assert!(by_label("dry-stalled").contains("still going after two minutes"));
    let html = by_label("dry-not-started");
    assert!(
        html.contains(ApiErrorKind::Busy.sentence()) && html.contains(">Try again</button>"),
        "{html}"
    );
    let html = by_label("dry-not-confirmed");
    assert!(
        html.contains("could not confirm that the dry run started"),
        "{html}"
    );
    assert!(!html.contains("Press it again"), "no blind retry: {html}");
    let html = by_label("dry-flow-went-off");
    assert!(
        html.contains("switched off") && !html.contains(">Try again</button>"),
        "{html}"
    );
}

#[test]
fn no_live_run_or_run_again_is_offered() {
    // Across every golden state: no control that answers, repeats, stops or starts a live run.
    let allowed = [
        "Try again",
        "Check again",
        "Show more flows",
        "Show older runs",
        "Dry run\u{2026}",
        "Run the dry run",
        "Close",
        "Try another sample",
        "\u{2190} Back to the runs",
        // The answers of a waiting run.
        "Print this run\u{2026}",
        "Reject this run",
        "Try the step again\u{2026}",
        "Skip the step\u{2026}",
        "Stop this run",
    ];
    let forbidden = [
        "Run again",
        "Run now",
        "Run live",
        "Print now",
        "Confirm",
        "Stop the run",
        "Retry the step",
        "Test mode",
        "Open the flow",
        "Excerpt",
    ];
    for (label, case) in cases() {
        let html = render(case);
        for button in html.split("<button").skip(1) {
            let (tag, rest) = button.split_once('>').expect("a tag");
            assert!(tag.contains("type=\"button\""), "{label}: {tag}");
            let text = rest.split('<').next().unwrap_or("");
            let row = tag.contains("class=\"conn-row\"") || tag.contains("hist-run-open");
            assert!(
                row || allowed.contains(&text),
                "{label}: unexpected button {text:?}"
            );
        }
        for control in ["<input", "<select", "<form", "type=\"password\""] {
            assert!(!html.contains(control), "{label}: {control}");
        }
        // A text field exists only for the sample of a dry run.
        if html.contains("<textarea") {
            assert!(label.starts_with("dry-input"), "{label}");
        }
        for phrase in forbidden {
            assert!(!html.contains(phrase), "{label}: {phrase}");
        }
    }
}

// ---- the corpus ---------------------------------------------------------------------------------

#[test]
fn history_texts_are_inert_for_the_corpus() {
    let list = |t: reyin_editor_core::screens::DisplayText| {
        let mut m = HistoryModel::new();
        m.begin_read(true);
        let g = m.list_generation();
        let mut row = FlowRow::basic("a", "x", true);
        row.name = t;
        m.apply_flows(
            g,
            &Page::new(vec![row], PageRequest::control(100), None, None),
        );
        m.choose(&flow("a"));
        let g = m.runs_generation();
        m.apply_runs_first(&flow("a"), g, Ok(runs_page(every_state(), None)));
        m
    };
    assert_corpus_inert("FlowChoice.name", |t| mount(case_of(&list(t))));
    assert_corpus_inert("FlowRow.name (history screen)", |t| {
        mount(case_of(&list(t)))
    });
    let open =
        |change: &dyn Fn(&mut RunDetail, &mut RunRow, reyin_editor_core::screens::DisplayText),
         t| {
            let mut m = with_runs(vec![run(6, "awaiting_confirmation", None)], None);
            let mut d = detail(RunState::AwaitingConfirmation);
            let mut r = run(6, "awaiting_confirmation", None);
            change(&mut d, &mut r, t);
            // A run row with an excerpt is read as a page, so the list carries it too.
            let g = m.runs_generation();
            m.apply_runs_first(&flow("orders"), g, Ok(runs_page(vec![r], None)));
            m.open_run(&run_id("run-6"));
            let g = m.open_generation();
            m.apply_detail(&run_id("run-6"), g, Ok(d));
            mount(case_of(&m))
        };
    assert_corpus_inert("RunRow.excerpt", |t| {
        open(&|_, r, t| r.excerpt = Some(t), t)
    });
    assert_corpus_inert("StepRow.id", |t| open(&|d, _, t| d.steps[0].id = t, t));
    assert_corpus_inert("BatchRow.id", |t| open(&|d, _, t| d.batches[0].id = t, t));
    assert_corpus_inert("Awaiting.step", |t| {
        open(
            &|d, _, t| {
                d.awaiting = Some(Awaiting {
                    hold: reyin_editor_core::screens::automation::history::Hold::Cap,
                    step: Some(t),
                    labels: Some(3),
                });
            },
            t,
        )
    });
    // The excerpt also shows in the list's detail only; a step id is text in a code-like span.
    let html = by_label("hostile-detail");
    assert!(
        !html.contains("<img") && !html.contains("onerror=alert(1)>"),
        "{html}"
    );
}

#[test]
fn a_sample_with_markup_is_text_in_the_field_and_never_an_attribute() {
    let m = dry_of("orders", |m| {
        m.edit_sample(&format!("{{\"k\":\"{HOSTILE}\"}}"))
    });
    let html = render(case_of(&m));
    assert!(html.contains("<textarea"), "{html}");
    assert!(!html.contains("<img"), "{html}");
}

// ---- the keyboard -------------------------------------------------------------------------------

#[derive(Props, Clone, PartialEq)]
struct Probe {
    mode: u8,
}

fn probe_model(mode: u8) -> HistoryModel {
    match mode {
        // The list of flows only.
        0 => with_flows(),
        // A flow chosen, with runs.
        1 => with_runs(every_state(), None),
        // A run open.
        2 => with_open(5, Some(Ok(detail(RunState::Succeeded)))),
        // The dry run panel.
        _ => dry_of("orders", |_| {}),
    }
}

/// The screen with a log of the actions it sent, written into the page.
fn probe(p: Probe) -> Element {
    let mut log = use_signal(Vec::<HistoryAction>::new);
    let text = format!("{:?}", log());
    let case = case_of(&probe_model(p.mode));
    rsx! {
        HistoryView {
            state: case.state,
            flows: case.flows,
            more_flows: true,
            chosen: case.chosen,
            on_event: move |e| log.write().push(e),
        }
        pre { id: "event-log", "{text}" }
    }
}

fn probe_dom(mode: u8) -> (VirtualDom, Mutations) {
    install_test_converter();
    let mut dom = VirtualDom::new_with_props(probe, Probe { mode });
    let edits = dom.rebuild_to_vec();
    (dom, edits)
}

fn logged(dom: &mut VirtualDom) -> String {
    dom.render_immediate(&mut Mutations::default());
    let html = dioxus_ssr::render(dom);
    let start = html.find("id=\"event-log\">").expect("the log") + "id=\"event-log\">".len();
    let end = html[start..].find("</pre>").expect("end of log");
    html[start..start + end].to_owned()
}

#[test]
fn enter_and_space_choose_a_flow_and_open_a_run() {
    let (mut dom, edits) = probe_dom(0);
    let first = element_id(&edits, "hist-flow-0");
    let second = element_id(&edits, "hist-flow-1");
    dom.runtime()
        .handle_event("keydown", key_event(Key::Enter), first);
    dom.runtime()
        .handle_event("keydown", key_event(Key::Character(" ".into())), second);
    assert_eq!(logged(&mut dom), "[Choose(FlowId(..)), Choose(FlowId(..))]");
    // Arrows and other keys only move the keyboard: they choose nothing.
    for key in [
        Key::Tab,
        Key::ArrowDown,
        Key::ArrowUp,
        Key::Home,
        Key::End,
        Key::Character("x".into()),
    ] {
        dom.runtime().handle_event("keydown", key_event(key), first);
    }
    assert_eq!(logged(&mut dom).matches("Choose").count(), 2);
    let (mut dom, edits) = probe_dom(1);
    let row = element_id(&edits, "hist-run-0");
    dom.runtime()
        .handle_event("keydown", key_event(Key::Enter), row);
    assert_eq!(logged(&mut dom), "[OpenRun(RunId(..))]");
}

#[test]
fn escape_closes_the_dry_run_panel_and_the_open_run() {
    let (mut dom, edits) = probe_dom(3);
    let panel = element_id(&edits, "hist-dry");
    dom.runtime()
        .handle_event("keydown", key_event(Key::Enter), panel);
    assert_eq!(logged(&mut dom), "[]", "Enter in the panel does nothing");
    dom.runtime()
        .handle_event("keydown", key_event(Key::Escape), panel);
    assert_eq!(logged(&mut dom), "[CloseDry]");
    // The run detail: Escape (from anywhere in it) goes back to the table.
    let html = render(case_of(&probe_model(2)));
    assert!(html.contains("id=\"hist-back\""), "{html}");
}

#[test]
fn typing_in_the_sample_field_sends_the_text_and_its_debug_shows_only_the_length() {
    let (mut dom, edits) = probe_dom(3);
    let field = element_id(&edits, "hist-sample");
    dom.runtime()
        .handle_event("input", form_event("{\"a\":1}"), field);
    // The action reached the handler; its `Debug` shows the length of the text, never the text.
    assert_eq!(logged(&mut dom), "[EditSample(7 bytes)]");
}

#[test]
fn tab_order_is_the_page_order_of_native_buttons() {
    let order = |case: Case| -> Vec<String> {
        render(case)
            .split("<button")
            .skip(1)
            .map(|b| {
                let (tag, rest) = b.split_once('>').expect("a tag");
                let label = tag
                    .split("aria-label=\"")
                    .nth(1)
                    .and_then(|l| l.split('"').next())
                    .map(str::to_owned);
                label.unwrap_or_else(|| rest.split('<').next().unwrap_or("").to_owned())
            })
            .collect()
    };
    let mut m = dry_of("orders", |_| {});
    m.apply_runs_more(
        &flow("orders"),
        m.runs_generation(),
        &Cursor::new("x".into()),
        Ok(runs_page(vec![], None)),
    );
    let html = render(case_of(&m));
    assert!(!html.contains("tabindex"), "{html}");
    assert_eq!(
        order(case_of(&m)),
        [
            "Check again",
            "Show the runs of Print a shipping label for each paid order (flow 1)",
            "Show the runs of Pick list every 15 minutes (flow 2)",
            "Show the runs of Wholesale price tags (flow 3)",
            "Run the dry run",
            "Close",
            "Open the run from 2023-11-14 22:14 UTC (row 1)",
        ]
    );
    // The detail: Back comes first.
    let detail_order = order(case_of(&with_open(
        5,
        Some(Ok(detail(RunState::Succeeded))),
    )));
    assert_eq!(
        detail_order.last().map(String::as_str),
        Some("\u{2190} Back to the runs")
    );
    assert_eq!(html.matches("aria-current=\"true\"").count(), 1, "{html}");
}

// ---- the state-holding layer, against the fake daemon ---------------------------------------------

#[derive(Props, Clone)]
struct Drive {
    api: Rc<FakeAutomationApi>,
    actions: Vec<HistoryAction>,
    /// Start every action at once (each its own task) instead of one after the other.
    concurrent: bool,
}

impl PartialEq for Drive {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.api, &other.api)
            && self.actions == other.actions
            && self.concurrent == other.concurrent
    }
}

fn drive(p: Drive) -> Element {
    let sig = Sig::new();
    use_hook(move || {
        let api: Rc<dyn AutomationApi> = p.api.clone();
        let actions = p.actions.clone();
        let concurrent = p.concurrent;
        spawn(async move {
            read_all(api.clone(), sig).await;
            if concurrent {
                for action in actions {
                    spawn(handle(api.clone(), sig, action));
                }
                return;
            }
            for action in actions {
                handle(api.clone(), sig, action).await;
            }
        });
    });
    history_element(sig, EventHandler::new(|_| {}))
}

/// Run the drive for `turns` short waits of a paused clock and render the end.
fn settle_with(
    api: &Rc<FakeAutomationApi>,
    actions: Vec<HistoryAction>,
    concurrent: bool,
    secs: u64,
) -> String {
    let mut dom = VirtualDom::new_with_props(
        drive,
        Drive {
            api: api.clone(),
            actions,
            concurrent,
        },
    );
    dom.rebuild_in_place();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .expect("runtime");
    runtime.block_on(async {
        let start = tokio::time::Instant::now();
        while start.elapsed() < std::time::Duration::from_secs(secs) {
            let _ =
                tokio::time::timeout(std::time::Duration::from_secs(1), dom.wait_for_work()).await;
            dom.render_immediate(&mut Mutations::default());
        }
    });
    dioxus_ssr::render(&dom)
}

fn settle(api: &Rc<FakeAutomationApi>, actions: Vec<HistoryAction>) -> String {
    settle_with(api, actions, false, 3)
}

/// Two flows with runs: `orders` has 30 runs, `pick` has one.
fn scripted() -> Rc<FakeAutomationApi> {
    let api = Rc::new(FakeAutomationApi::new());
    api.hub().script(|s| s.flows = flows());
    api.history().script(|s| {
        s.runs = vec![
            (
                flow("orders"),
                (0..30)
                    .rev()
                    .map(|n| run(n + 100, "succeeded", None))
                    .collect(),
            ),
            (flow("pick"), vec![run(1, "failed", Some("timeout"))]),
        ];
        s.details = vec![
            (run_id("run-129"), detail(RunState::Succeeded)),
            (run_id("run-128"), detail(RunState::Succeeded)),
        ];
    });
    api
}

fn flow_calls(api: &FakeAutomationApi) -> usize {
    api.history()
        .calls()
        .iter()
        .filter(|c| matches!(c, HistoryCall::FlowHistory { .. }))
        .count()
}

#[test]
fn the_first_read_lists_the_flows_and_waits_for_a_choice() {
    let api = scripted();
    let html = settle(&api, vec![]);
    assert!(
        html.contains("Wholesale price tags") && html.contains("Choose a flow"),
        "{html}"
    );
    assert!(
        api.history().calls().is_empty(),
        "no runs are read before a choice"
    );
    // One flow only: it is chosen, and its runs are read.
    let api = Rc::new(FakeAutomationApi::new());
    api.hub()
        .script(|s| s.flows = vec![FlowRow::basic("orders", "Only flow", true)]);
    api.history()
        .script(|s| s.runs = vec![(flow("orders"), vec![run(1, "succeeded", None)])]);
    let html = settle(&api, vec![]);
    assert!(
        html.contains("Succeeded") && html.contains("Dry run\u{2026}"),
        "{html}"
    );
    assert_eq!(flow_calls(&api), 1);
}

#[test]
fn choosing_a_flow_reads_its_runs_and_more_pages_read_older_ones() {
    let api = scripted();
    let html = settle(&api, vec![HistoryAction::Choose(flow("orders"))]);
    assert_eq!(html.matches("hist-run-open").count(), 25, "{html}");
    assert!(html.contains("Show older runs"), "{html}");
    // Choosing it again reads nothing more (Enter on its row and the click it also makes).
    let api = scripted();
    let _ = settle(
        &api,
        vec![
            HistoryAction::Choose(flow("orders")),
            HistoryAction::Choose(flow("orders")),
        ],
    );
    assert_eq!(flow_calls(&api), 1);
    // Older runs: five more, and then no button.
    let api = scripted();
    let html = settle(
        &api,
        vec![
            HistoryAction::Choose(flow("orders")),
            HistoryAction::MoreRuns,
        ],
    );
    assert_eq!(html.matches("hist-run-open").count(), 30, "{html}");
    assert!(!html.contains("Show older runs"), "{html}");
    // The request pages in 25, within the cap of 100.
    assert!(
        api.history()
            .calls()
            .iter()
            .all(|c| !matches!(c, HistoryCall::FlowHistory { limit, .. } if *limit != 25))
    );
}

#[test]
fn a_failed_read_of_the_runs_says_so_and_try_again_reads() {
    let api = scripted();
    api.history()
        .script(|s| s.failing = Some(ApiError::new(ApiErrorKind::Busy)));
    let html = settle(&api, vec![HistoryAction::Choose(flow("orders"))]);
    assert!(
        html.contains(ApiErrorKind::Busy.sentence()) && html.contains("Try again"),
        "{html}"
    );
    api.history().script(|s| s.failing = None);
    let html = settle(
        &api,
        vec![
            HistoryAction::Choose(flow("orders")),
            HistoryAction::ReloadRuns,
        ],
    );
    assert!(
        html.contains("hist-run-open") && !html.contains(ApiErrorKind::Busy.sentence()),
        "{html}"
    );
}

#[test]
fn opening_a_run_reads_its_steps_and_closing_it_goes_back() {
    let api = scripted();
    let html = settle(
        &api,
        vec![
            HistoryAction::Choose(flow("orders")),
            HistoryAction::OpenRun(run_id("run-129")),
        ],
    );
    assert!(
        html.contains("print_label") && html.contains("batch-2291"),
        "{html}"
    );
    assert!(html.contains("Back to the runs"), "{html}");
    // A finished run is read once: no watching.
    assert_eq!(
        api.history()
            .calls()
            .iter()
            .filter(|c| matches!(c, HistoryCall::RunDetail))
            .count(),
        1
    );
    assert!(
        !api.history()
            .calls()
            .iter()
            .any(|c| matches!(c, HistoryCall::Watch { .. }))
    );
    let html = settle(
        &api,
        vec![
            HistoryAction::Choose(flow("orders")),
            HistoryAction::OpenRun(run_id("run-129")),
            HistoryAction::CloseRun,
        ],
    );
    assert!(
        html.contains("hist-run-open") && !html.contains("Back to the runs"),
        "{html}"
    );
    // A run the service does not know: its error, with Try again.
    let html = settle(
        &api,
        vec![
            HistoryAction::Choose(flow("orders")),
            HistoryAction::OpenRun(run_id("run-127")),
        ],
    );
    assert!(html.contains(ApiErrorKind::NotFound.sentence()), "{html}");
}

/// Drive `actions` on a paused clock for `secs` seconds, calling `at(second)` each second so a test
/// can change what the fake daemon says, and render the end.
fn run_with_clock(
    api: &Rc<FakeAutomationApi>,
    actions: Vec<HistoryAction>,
    secs: u64,
    mut at: impl FnMut(u64),
) -> String {
    let mut dom = VirtualDom::new_with_props(
        drive,
        Drive {
            api: api.clone(),
            actions,
            concurrent: false,
        },
    );
    dom.rebuild_in_place();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .expect("runtime");
    runtime.block_on(async {
        let start = tokio::time::Instant::now();
        let mut second = 0;
        while start.elapsed() < std::time::Duration::from_secs(secs) {
            let _ =
                tokio::time::timeout(std::time::Duration::from_secs(1), dom.wait_for_work()).await;
            dom.render_immediate(&mut Mutations::default());
            let now = start.elapsed().as_secs();
            while second < now {
                second += 1;
                at(second);
            }
        }
    });
    dioxus_ssr::render(&dom)
}

fn open_run_actions(n: &str) -> Vec<HistoryAction> {
    vec![
        HistoryAction::Choose(flow("orders")),
        HistoryAction::OpenRun(run_id(n)),
    ]
}

fn counts(api: &FakeAutomationApi) -> (usize, Vec<u64>) {
    let calls = api.history().calls();
    let details = calls
        .iter()
        .filter(|c| matches!(c, HistoryCall::RunDetail))
        .count();
    let watches = calls
        .iter()
        .filter_map(|c| match c {
            HistoryCall::Watch { since_seq } => Some(*since_seq),
            _ => None,
        })
        .collect();
    (details, watches)
}

#[test]
fn a_working_run_is_read_whole_until_it_ends_and_then_left_alone() {
    let api = scripted();
    api.history().script(|s| {
        s.runs = vec![(flow("orders"), vec![run(5, "running", None)])];
        s.details = vec![(
            run_id("run-5"),
            RunDetail::new(
                RunState::Running,
                1,
                vec![StepRow::from_parts("a", "running", 1, None)],
                vec![],
                None,
            ),
        )];
    });
    let fake = api.clone();
    let html = run_with_clock(&api, open_run_actions("run-5"), 40, |second| {
        if second == 5 {
            fake.history().script(|s| {
                s.details = vec![(
                    run_id("run-5"),
                    RunDetail::new(
                        RunState::Succeeded,
                        2,
                        vec![StepRow::from_parts("a", "succeeded", 1, None)],
                        vec![],
                        None,
                    ),
                )];
            });
        }
    });
    assert!(html.contains("Succeeded means the flow finished"), "{html}");
    // The first read, then a whole read every 2 s (2, 4 and 6 s: the one at 6 s sees the end), and
    // none after: the run is over. No read by counter while it works.
    let (details, watches) = counts(&api);
    assert_eq!(details, 4, "{:?}", api.history().calls());
    assert!(watches.is_empty(), "{watches:?}");
}

#[test]
fn step_progress_shows_while_the_runs_counter_does_not_move() {
    // The service's counter changes when the run changes state, not when a step finishes: the state
    // stays Running and the counter stays 1 while a second step appears. A read by counter would say
    // "unchanged" and hide it.
    let api = scripted();
    let steps = |n: usize| -> Vec<StepRow> {
        (0..n)
            .map(|i| {
                StepRow::from_parts(
                    &format!("step_{i}"),
                    if i + 1 == n { "running" } else { "succeeded" },
                    1,
                    None,
                )
            })
            .collect()
    };
    api.history().script(|s| {
        s.runs = vec![(flow("orders"), vec![run(5, "running", None)])];
        s.details = vec![(
            run_id("run-5"),
            RunDetail::new(RunState::Running, 1, steps(1), vec![], None),
        )];
    });
    let fake = api.clone();
    let html = run_with_clock(&api, open_run_actions("run-5"), 7, |second| {
        if second == 3 {
            fake.history().script(|s| {
                s.details = vec![(
                    run_id("run-5"),
                    RunDetail::new(RunState::Running, 1, steps(3), vec![], None),
                )];
            });
        }
    });
    assert!(html.contains("step_2") && html.contains("step_1"), "{html}");
    assert!(
        html.contains("Working through its steps") || html.contains("working through its steps"),
        "{html}"
    );
}

#[test]
fn a_waiting_run_is_read_by_counter_and_stays_unchanged_when_nothing_moves() {
    let api = scripted();
    api.history().script(|s| {
        s.runs = vec![(flow("orders"), vec![run(6, "awaiting_confirmation", None)])];
        let mut d = detail(RunState::AwaitingConfirmation);
        d.seq = 3;
        d.awaiting = Some(Awaiting::from_parts("cap", Some("print_label"), Some(240)));
        s.details = vec![(run_id("run-6"), d)];
    });
    let html = run_with_clock(&api, open_run_actions("run-6"), 25, |_| {});
    assert!(html.contains("That step would print 240 labels."), "{html}");
    // The first read whole, then by counter every 10 s (10 s, 20 s): the answer is "unchanged".
    let (details, watches) = counts(&api);
    assert_eq!(details, 1);
    assert_eq!(watches, [3, 3]);
}

#[test]
fn a_dry_run_starts_with_the_sample_clears_it_and_is_watched_to_the_end() {
    let api = scripted();
    api.history().script(|s| {
        s.details = vec![(run_id("dry-1"), detail(RunState::Succeeded))];
    });
    let sample = "{\"customer\":\"CANARY-sample\"}";
    let html = settle(
        &api,
        vec![
            HistoryAction::Choose(flow("orders")),
            HistoryAction::OpenDry,
            HistoryAction::EditSample(sample.to_owned()),
            HistoryAction::RunDry,
        ],
    );
    // The sample reached the call once, and is nowhere on the page.
    let dry_calls: Vec<HistoryCall> = api
        .history()
        .calls()
        .into_iter()
        .filter(|c| matches!(c, HistoryCall::DryRun { .. }))
        .collect();
    assert_eq!(dry_calls.len(), 1);
    assert!(
        matches!(&dry_calls[0], HistoryCall::DryRun { payload: Some(p) } if p.contains("CANARY-sample"))
    );
    assert!(!html.contains("CANARY"), "{html}");
    assert!(html.contains("Nothing was printed or sent."), "{html}");
    assert!(html.contains("print_label"), "{html}");
}

#[test]
fn a_dry_run_of_a_flow_that_is_off_makes_no_call() {
    let api = scripted();
    let html = settle(
        &api,
        vec![
            HistoryAction::Choose(flow("wholesale")),
            HistoryAction::OpenDry,
            HistoryAction::RunDry,
        ],
    );
    assert!(html.contains("switched off"), "{html}");
    assert!(
        !api.history()
            .calls()
            .iter()
            .any(|c| matches!(c, HistoryCall::DryRun { .. }))
    );
}

#[test]
fn a_dry_run_the_service_refuses_shows_the_reason_and_keeps_no_sample() {
    let api = scripted();
    // The flow went off after the list was read: the service refuses.
    api.history().script(|s| {
        s.dry_failing = Some(ApiError::new(ApiErrorKind::Refused).with_code("flow_off"));
    });
    let html = settle(
        &api,
        vec![
            HistoryAction::Choose(flow("orders")),
            HistoryAction::OpenDry,
            HistoryAction::EditSample("{\"customer\":\"CANARY-sample\"}".to_owned()),
            HistoryAction::RunDry,
        ],
    );
    assert!(html.contains("switched off"), "{html}");
    assert!(!html.contains("CANARY"), "{html}");
    // A double press runs once: the second finds the panel no longer waiting.
    let api = scripted();
    let _ = settle_with(
        &api,
        vec![
            HistoryAction::Choose(flow("orders")),
            HistoryAction::OpenDry,
            HistoryAction::RunDry,
            HistoryAction::RunDry,
        ],
        true,
        5,
    );
    let dry = api
        .history()
        .calls()
        .iter()
        .filter(|c| matches!(c, HistoryCall::DryRun { .. }))
        .count();
    assert!(dry <= 1, "{dry}");
}

#[test]
fn a_slow_answer_for_another_flow_does_not_replace_the_runs_shown() {
    // `orders` answers late, `pick` at once; the person chose `pick` last.
    let api = scripted();
    api.history().script(|s| {
        s.delay_turns = 30;
        s.slow_flows = vec![flow("orders")];
    });
    let html = settle_with(
        &api,
        vec![
            HistoryAction::Choose(flow("orders")),
            HistoryAction::Choose(flow("pick")),
        ],
        true,
        5,
    );
    assert_eq!(html.matches("hist-run-open").count(), 1, "{html}");
    assert!(
        html.contains("Show the runs of Pick list every 15 minutes (flow 2)"),
        "{html}"
    );
    assert!(
        html.contains("Failed") && !html.contains("Succeeded"),
        "{html}"
    );
}

#[test]
fn a_slow_detail_of_a_closed_run_is_dropped() {
    let api = scripted();
    api.history().script(|s| {
        s.delay_turns = 30;
        s.slow_runs = vec![run_id("run-129")];
    });
    let html = settle_with(
        &api,
        vec![
            HistoryAction::OpenRun(run_id("run-129")),
            HistoryAction::CloseRun,
        ],
        false,
        5,
    );
    assert!(
        !html.contains("batch-2291") && !html.contains("Back to the runs"),
        "{html}"
    );
}

#[test]
fn the_runs_are_read_again_on_the_clock_only_while_a_flow_is_chosen() {
    // The panel's tasks: the first read and the loop that reads again.
    #[derive(Props, Clone)]
    struct Looped {
        api: Rc<FakeAutomationApi>,
        first: Option<FlowId>,
    }
    impl PartialEq for Looped {
        fn eq(&self, other: &Self) -> bool {
            Rc::ptr_eq(&self.api, &other.api) && self.first == other.first
        }
    }
    fn looped(p: Looped) -> Element {
        let sig = Sig::new();
        use_hook(move || {
            let api: Rc<dyn AutomationApi> = p.api.clone();
            let first = p.first.clone();
            spawn(async move {
                read_all(api.clone(), sig).await;
                if let Some(first) = first {
                    handle(api.clone(), sig, HistoryAction::Choose(first)).await;
                }
            });
            spawn(refresh_loop(p.api.clone(), sig));
        });
        history_element(sig, EventHandler::new(|_| {}))
    }
    let run_for = |api: &Rc<FakeAutomationApi>, first: Option<FlowId>, secs: u64| {
        let mut dom = VirtualDom::new_with_props(
            looped,
            Looped {
                api: api.clone(),
                first,
            },
        );
        dom.rebuild_in_place();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .start_paused(true)
            .build()
            .expect("runtime");
        runtime.block_on(async {
            let start = tokio::time::Instant::now();
            while start.elapsed() < std::time::Duration::from_secs(secs) {
                let _ =
                    tokio::time::timeout(std::time::Duration::from_secs(1), dom.wait_for_work())
                        .await;
                dom.render_immediate(&mut Mutations::default());
            }
        });
    };
    // A flow chosen: one read at the start, then one every 15 seconds (15, 30, 45).
    let api = scripted();
    run_for(&api, Some(flow("orders")), 50);
    assert_eq!(flow_calls(&api), 4);
    // Nothing chosen: nothing is read.
    let api = scripted();
    run_for(&api, None, 50);
    assert_eq!(flow_calls(&api), 0);
}

#[test]
fn the_service_gone_hides_the_list_and_check_again_reads() {
    let api = Rc::new(FakeAutomationApi::new());
    api.hub().script(|s| {
        s.flows = flows();
        s.failing = vec![(
            reyin_editor_core::screens::automation::hub::HubCallKind::ListFlows,
            ApiError::new(ApiErrorKind::Transport),
        )];
    });
    let html = settle(&api, vec![]);
    assert!(
        html.contains("could not reach its background service") && !html.contains("hist-items"),
        "{html}"
    );
    api.hub().script(|s| s.failing.clear());
    let html = settle(&api, vec![HistoryAction::Reload]);
    assert!(html.contains("Wholesale price tags"), "{html}");
}

#[test]
fn a_dry_run_shows_as_one_when_the_service_says_so() {
    let html = by_label("runs-list-modes");
    assert_eq!(html.matches("Dry run</span>").count(), 1, "{html}");
    assert!(
        !html.contains("may be a dry run"),
        "every row says: no note: {html}"
    );
    // A service that does not say keeps the note and draws no chip.
    let html = by_label("runs-list");
    assert!(
        html.contains("may be a dry run") && !html.contains("Dry run</span>"),
        "{html}"
    );
    // The open run says so too, with what a dry run does.
    let mut m = with_runs(vec![run(3, "succeeded", None).with_mode("dry")], None);
    assert!(m.open_run(&run_id("run-3")));
    let g = m.open_generation();
    m.apply_detail(&run_id("run-3"), g, Ok(detail(RunState::Succeeded)));
    let html = render(case_of(&m));
    assert!(html.contains("It printed and sent nothing."), "{html}");
}
