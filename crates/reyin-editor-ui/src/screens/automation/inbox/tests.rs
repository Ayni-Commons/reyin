//! Tests of the confirmation inbox: a golden for each state, the engine texts through the
//! XSS corpus, the list read through the installed host, and the bounds.

use super::{InboxEvent, InboxPanel, InboxView};
use crate::corpus_harness::assert_corpus_inert;
use crate::host::{self, Host};
use dioxus::dioxus_core::Mutations;
use dioxus::prelude::*;
use reyin_editor_core::screens::automation::answers::{AnswerCall, Inbox, InboxState, WaitingRun};
use reyin_editor_core::screens::automation::history::{Awaiting, RunId};
use reyin_editor_core::screens::automation::hub::RunState;
use reyin_editor_core::screens::fakes::{FakeAutomationApi, FakeBatchApi};
use reyin_editor_core::screens::{ApiErrorKind, DisplayText};
use std::path::PathBuf;
use std::rc::Rc;

fn waiting(n: u64, flow: &str, state: RunState, awaiting: Option<Awaiting>) -> WaitingRun {
    WaitingRun::new(
        RunId::new(format!("run-{n}")),
        flow,
        state,
        Some(1_700_000_000 + n * 60),
        awaiting,
    )
}

fn cap(labels: Option<u64>) -> Option<Awaiting> {
    Some(Awaiting::from_parts("cap", Some("print"), labels))
}

fn list() -> Inbox {
    Inbox {
        rows: vec![
            waiting(
                1,
                "Harbor paid-order label",
                RunState::AwaitingConfirmation,
                cap(Some(240)),
            ),
            waiting(2, "Pick list", RunState::AwaitingConfirmation, cap(None)),
            waiting(
                3,
                "Wholesale tags",
                RunState::AwaitingConfirmation,
                Some(Awaiting::from_parts("paused", None, None)),
            ),
            waiting(4, "Returns", RunState::Interrupted, None),
        ],
        more_flows: false,
        more_runs: false,
    }
}

#[derive(Props, Clone, PartialEq)]
struct Case {
    state: InboxState,
    inbox: Inbox,
    note: Option<String>,
}

fn view(case: Case) -> Element {
    rsx! {
        InboxView {
            state: case.state,
            inbox: case.inbox,
            note: case.note,
            on_event: |_: InboxEvent| {},
        }
    }
}

fn render(case: Case) -> String {
    let mut dom = VirtualDom::new_with_props(view, case);
    dom.rebuild_in_place();
    dioxus_ssr::render(&dom)
}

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

fn cases() -> Vec<(&'static str, Case)> {
    let case = |state, inbox, note| Case { state, inbox, note };
    vec![
        ("loading", case(InboxState::Loading, Inbox::default(), None)),
        ("empty", case(InboxState::Empty, Inbox::default(), None)),
        (
            "error",
            case(
                InboxState::Error(ApiErrorKind::Transport),
                Inbox::default(),
                None,
            ),
        ),
        ("list", case(InboxState::List, list(), None)),
        (
            "list-cut",
            case(
                InboxState::List,
                Inbox {
                    more_flows: true,
                    more_runs: true,
                    ..list()
                },
                None,
            ),
        ),
        (
            "list-after-answer",
            case(
                InboxState::List,
                list(),
                Some("The answer was taken. The list is read again.".to_owned()),
            ),
        ),
    ]
}

#[test]
fn golden_inbox_states() {
    for (label, case) in cases() {
        golden(&format!("inbox-{label}"), &render(case));
    }
}

#[test]
fn the_inbox_says_what_each_run_waits_for() {
    let html = render(Case {
        state: InboxState::List,
        inbox: list(),
        note: None,
    });
    assert!(
        html.contains("up to 240 labels. A later step may ask again."),
        "{html}"
    );
    assert!(
        html.contains("the service does not say how many labels"),
        "{html}"
    );
    assert!(html.contains("Automation is paused"), "{html}");
    assert!(html.contains("Interrupted: the service stopped"), "{html}");
    assert!(html.contains("Print this run"), "{html}");
    assert!(html.contains("Try the step again"), "{html}");
}

#[test]
fn inbox_is_bounded_and_says_so() {
    let html = render(Case {
        state: InboxState::List,
        inbox: Inbox {
            more_flows: true,
            ..list()
        },
        note: None,
    });
    assert!(html.contains("Showing the first 50 flows."), "{html}");
}

#[test]
fn engine_text_in_the_inbox_is_inert() {
    assert_corpus_inert("WaitingRun.flow (inbox)", |t| {
        let mut inbox = list();
        inbox.rows[0].flow = t;
        VirtualDom::new_with_props(
            view,
            Case {
                state: InboxState::List,
                inbox,
                note: None,
            },
        )
    });
    assert_corpus_inert("Awaiting.step (inbox)", |t: DisplayText| {
        let mut inbox = list();
        inbox.rows[0].awaiting = Some(Awaiting {
            hold: reyin_editor_core::screens::automation::history::Hold::Cap,
            step: Some(t),
            labels: Some(3),
        });
        VirtualDom::new_with_props(
            view,
            Case {
                state: InboxState::List,
                inbox,
                note: None,
            },
        )
    });
}

fn panel() -> Element {
    rsx! { InboxPanel {} }
}

fn settle(api: &Rc<FakeAutomationApi>) -> String {
    host::install(Host {
        batch: Rc::new(FakeBatchApi::new()),
        automation: api.clone(),
    });
    let mut dom = VirtualDom::new(panel);
    dom.rebuild_in_place();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        for _ in 0..30 {
            let _ = tokio::time::timeout(std::time::Duration::from_millis(5), dom.wait_for_work())
                .await;
            dom.render_immediate(&mut Mutations::default());
        }
    });
    let html = dioxus_ssr::render(&dom);
    host::uninstall();
    html
}

#[test]
fn the_panel_reads_the_inbox_through_the_installed_host() {
    let api = Rc::new(FakeAutomationApi::new());
    api.answers().script(|s| s.inbox = list());
    let html = settle(&api);
    assert!(
        html.contains("Harbor paid-order label") && html.contains("Returns"),
        "{html}"
    );
    assert_eq!(api.answers().calls(), [AnswerCall::Inbox]);
    // An empty inbox and a failed read say so.
    let empty = Rc::new(FakeAutomationApi::new());
    assert!(settle(&empty).contains("Nothing waits for you"));
    let failing = Rc::new(FakeAutomationApi::failing(ApiErrorKind::Transport));
    failing.answers().script(|s| {
        s.failing = Some(reyin_editor_core::screens::ApiError::new(
            ApiErrorKind::Transport,
        ))
    });
    let html = settle(&failing);
    assert!(html.contains(ApiErrorKind::Transport.sentence()), "{html}");
}

#[test]
fn a_hostile_inbox_through_the_fake_host_draws_no_markup() {
    for index in 0..reyin_editor_core::screens::corpus::XSS_CORPUS.len() {
        let api = Rc::new(FakeAutomationApi::hostile(index));
        let html = settle(&api);
        for banned in ["<script", "<img", "<svg", "<iframe", "<style", "<a href"] {
            assert!(
                !html.contains(banned),
                "{banned} in corpus string #{index}: {html}"
            );
        }
    }
}

#[test]
fn the_inbox_actions_are_native_buttons_in_tab_order_with_names() {
    // Keyboard row "inbox Print, Try again, Stop": real buttons, named, in the page order
    // of the rows, none taken out of the tab order.
    let html = render(Case {
        state: InboxState::List,
        inbox: list(),
        note: None,
    });
    assert!(!html.contains("tabindex"), "{html}");
    let names: Vec<String> = html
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
    assert!(names.iter().all(|n| !n.is_empty()), "{names:?}");
    let at = |word: &str| names.iter().position(|n| n.contains(word));
    let (print, retry, stop) = (at("Print this run"), at("Try the step again"), at("Stop"));
    assert!(
        print.is_some() && retry.is_some() && stop.is_some(),
        "{names:?}"
    );
    assert!(print < retry, "page order: {names:?}");
}
