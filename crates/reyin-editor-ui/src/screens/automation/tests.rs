//! Tests of the Automations hub: every state it can reach has a golden HTML, every
//! text field of the daemon goes through the XSS corpus, the keyboard paths work, and the
//! state-holding layer turns events into the right calls on the fake daemon. One golden per state
//! (the DOM does not differ between the light and dark themes); regenerate with `REYIN_BLESS=1`.

use super::hub::{FlowsHub, HubEvent, HubView, Sig, handle, hub_element, read_all};
use crate::corpus_harness::assert_corpus_inert;
use crate::host::{self, Host};
use crate::inspector_tests::{element_id, install_test_converter, key_event};
use dioxus::dioxus_core::Mutations;
use dioxus::prelude::*;
use reyin_editor_core::screens::automation::hub::{
    ConnectionName, ConnectionRow, Credential, FlowId, FlowRow, FlowState, HooksConnection,
    HooksStatus, HubCall, LastRun, ListenerState, NotRunningReason, PollerRole, PollerRow,
    PollerState, Rejected, RunBrief, RunProblem, RunState, TriggerKind, TriggerSummary,
};
use reyin_editor_core::screens::automation::model::{
    ConnectionView, HubNotice, HubState, PauseState,
};
use reyin_editor_core::screens::fakes::{FakeAutomationApi, FakeBatchApi};
use reyin_editor_core::screens::{ApiErrorKind, DisplayText, display_text};
use std::path::PathBuf;
use std::rc::Rc;

// ---- the cases ------------------------------------------------------------------------------------

#[derive(Props, Clone, PartialEq)]
struct Case {
    state: HubState,
    rows: Vec<FlowRow>,
    has_more: bool,
    more_connections: bool,
    pause: PauseState,
    notice: Option<HubNotice>,
    connections: Vec<ConnectionView>,
    hooks: Option<HooksStatus>,
    delete_ask: Option<FlowRow>,
    busy: bool,
}

impl Case {
    fn new(state: HubState, rows: Vec<FlowRow>) -> Self {
        Self {
            state,
            rows,
            has_more: false,
            more_connections: false,
            pause: PauseState::Running,
            notice: None,
            connections: Vec::new(),
            hooks: None,
            delete_ask: None,
            busy: false,
        }
    }
}

fn view(case: Case) -> Element {
    rsx! {
        HubView {
            state: case.state,
            rows: case.rows,
            has_more: case.has_more,
            more_connections: case.more_connections,
            pause: case.pause,
            notice: case.notice,
            connections: case.connections,
            hooks: case.hooks,
            delete_ask: case.delete_ask,
            busy: case.busy,
            on_event: |_| {},
        }
    }
}

fn render(case: Case) -> String {
    let mut dom = VirtualDom::new_with_props(view, case);
    dom.rebuild_in_place();
    dioxus_ssr::render(&dom)
}

fn run(state: RunState, problem: Option<RunProblem>) -> LastRun {
    LastRun::Ran(RunBrief {
        state,
        problem,
        started_at: Some(1_700_000_000),
        ended_at: Some(1_700_000_060),
    })
}

fn flow(id: &str, name: &str, enabled: bool, last: LastRun) -> FlowRow {
    let mut row = FlowRow::basic(id, name, enabled);
    row.last = last;
    row.triggers = vec![TriggerSummary {
        kind: TriggerKind::Webhook,
        connection: Some(display_text("harbor-shop", 80)),
        topic: Some(display_text("orders/paid", 80)),
        every_secs: None,
        reconcile_secs: None,
    }];
    row
}

/// Seven flows' worth of states, one of each chip.
fn mixed() -> Vec<FlowRow> {
    let mut imported = flow("imp", "Returns label (imported)", false, LastRun::Never);
    imported.approved = false;
    imported.state = FlowState::ImportedInactive;
    let mut held = flow(
        "held",
        "Pick list every 15 minutes",
        true,
        run(RunState::Succeeded, None),
    );
    held.held = true;
    vec![
        flow(
            "a",
            "Print a shipping label for each paid order",
            true,
            run(RunState::Succeeded, None),
        ),
        held,
        flow(
            "b",
            "Gift note label",
            true,
            run(RunState::Failed, Some(RunProblem::MissingValue)),
        ),
        flow(
            "c",
            "Wholesale price tags",
            true,
            run(RunState::AwaitingConfirmation, None),
        ),
        flow("d", "Restock shelf labels", false, LastRun::Never),
        imported,
        flow("e", "Seasonal sale tags", true, LastRun::NotRead),
    ]
}

fn connection(name: &str, quarantined: Option<bool>, queue: Option<u64>) -> ConnectionView {
    ConnectionView {
        row: ConnectionRow {
            id: ConnectionName::new(name.to_owned()),
            name: display_text(name, 80),
            preset: display_text("shop", 80),
            secret_present: true,
            flows: 2,
        },
        quarantined,
        queue_depth: queue,
        queue_capped: false,
    }
}

fn status() -> HooksStatus {
    let mut status = HooksStatus::listener_off();
    status.listener.state = ListenerState::Listening;
    status.listener.bind = Some(display_text("127.0.0.1:8633", 120));
    status.held_expiring = 2;
    status.warnings = vec![display_text(
        "1 pending deliveries will expire within 15 minutes",
        240,
    )];
    status.connections = vec![HooksConnection {
        id: ConnectionName::new("harbor-shop".into()),
        name: display_text("harbor-shop", 80),
        last_verified_at: Some(1_700_000_000),
        accepted: 4,
        duplicate: 0,
        rejected: Rejected {
            auth: 2,
            ..Rejected::default()
        },
        secret_ok: true,
        queue_depth: 3,
        queue_depth_capped: false,
        expiring_soon: 0,
        clock_skew_ms: None,
        polling: Vec::new(),
        credential: None,
    }];
    status
}

// ---- goldens --------------------------------------------------------------------------------------

fn golden(name: &str, html: &str) {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden/screens")
        .join(format!("{name}.html"));
    if std::env::var_os("REYIN_BLESS").is_some() {
        std::fs::create_dir_all(path.parent().expect("dir")).expect("create golden dir");
        std::fs::write(&path, format!("{html}\n")).expect("write golden");
        return;
    }
    let want = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("missing golden {name}: {e}; run with REYIN_BLESS=1"));
    assert_eq!(format!("{html}\n"), want, "golden {name} changed");
}

#[test]
fn golden_hub_states() {
    let hostile = "<img src=x onerror=alert(1)> Order & \"quotes\" 'q'";
    let mut list = Case::new(HubState::List, mixed());
    list.connections = vec![
        connection("harbor-shop", Some(false), Some(3)),
        connection("old-shop", Some(true), Some(0)),
    ];
    list.hooks = Some(status());
    list.has_more = true;
    list.notice = Some(HubNotice::TurnedOn);
    let mut more = Case::new(HubState::List, mixed());
    more.connections = vec![connection("harbor-shop", Some(false), None)];
    more.more_connections = true;
    let mut paused = Case::new(HubState::List, mixed());
    paused.pause = PauseState::Paused;
    paused.notice = Some(HubNotice::Paused);
    let mut unknown = Case::new(HubState::List, vec![flow("a", "A", true, LastRun::Never)]);
    unknown.pause = PauseState::Unknown;
    let mut failed = Case::new(
        HubState::ErrorReading(ApiErrorKind::Transport),
        vec![flow("e", "Seasonal sale tags", true, LastRun::NotRead)],
    );
    failed.has_more = true;
    let mut ask = Case::new(HubState::List, mixed());
    ask.delete_ask = Some(flow(
        "a",
        "Print a shipping label for each paid order",
        true,
        LastRun::Never,
    ));
    let mut needs = Case::new(HubState::List, mixed());
    needs.notice = Some(HubNotice::NeedsApproval);
    let mut declined = Case::new(HubState::List, mixed());
    declined.notice = Some(HubNotice::NothingChanged);
    declined.pause = PauseState::Paused;
    let mut imported_only = mixed();
    imported_only.retain(|f| f.state == FlowState::ImportedInactive);
    let mut busy = Case::new(HubState::List, mixed());
    busy.busy = true;

    let cases: Vec<(&str, Case)> = vec![
        ("hub-list", list),
        ("hub-connections-more", more),
        ("hub-loading", Case::new(HubState::Loading, vec![])),
        ("hub-empty", Case::new(HubState::Empty, vec![])),
        (
            "hub-error-first-read",
            Case::new(HubState::ErrorReading(ApiErrorKind::Busy), vec![]),
        ),
        ("hub-error-rows-kept", failed),
        (
            "hub-hostile-name",
            Case::new(
                HubState::List,
                vec![flow("x", hostile, true, run(RunState::Succeeded, None))],
            ),
        ),
        ("hub-imported-off", Case::new(HubState::List, imported_only)),
        ("hub-paused", paused),
        ("hub-pause-unknown", unknown),
        ("hub-delete-dialog", ask),
        ("hub-needs-approval", needs),
        ("hub-resume-declined", declined),
        ("hub-busy", busy),
    ];
    for (name, case) in cases {
        golden(&format!("automations-{name}"), &render(case));
    }
    // A golden shows the hostile name escaped, never as markup.
    let html = render(Case::new(
        HubState::List,
        vec![flow("x", hostile, true, LastRun::Never)],
    ));
    assert!(
        html.contains("&#60;img src=x onerror=alert(1)&#62;"),
        "{html}"
    );
    assert!(!html.contains("<img"), "{html}");
}

// ---- states ---------------------------------------------------------------------------------------

#[test]
fn every_state_draws_its_reason_and_the_right_actions() {
    let buttons = |html: &str| html.matches("<button").count();
    // Loading: the reason, no flow table; the two pause buttons only (state Running shows Pause).
    let html = render(Case::new(HubState::Loading, vec![]));
    assert!(
        html.contains("Reading flows from the background service") && !html.contains("<table"),
        "{html}"
    );
    // Create a flow, Import a flow and Pause.
    assert_eq!(buttons(&html), 3, "Create, Import and Pause: {html}");
    // Empty: an explanation, and the button that opens the builder. Importing and the
    // flow actions of later packages are not drawn.
    let html = render(Case::new(HubState::Empty, vec![]));
    assert!(
        html.contains("No flows yet") && html.contains("not in this version"),
        "{html}"
    );
    assert!(html.contains(">Create a flow</button>"), "{html}");
    // Import a flow is drawn; the empty-state examples are not.
    assert!(html.contains(">Import a flow\u{2026}</button>"), "{html}");
    for deferred in ["New flow", "Use this"] {
        assert!(!html.contains(deferred), "{deferred}: {html}");
    }
    assert_eq!(buttons(&html), 3);
    // Error with nothing read: the fixed sentence of its kind and Try again, in an alert.
    let html = render(Case::new(
        HubState::ErrorReading(ApiErrorKind::Transport),
        vec![],
    ));
    assert!(
        html.contains("role=\"alert\"") && html.contains(ApiErrorKind::Transport.sentence()),
        "{html}"
    );
    assert!(html.contains("Try again"), "{html}");
    // Error with rows: the rows stay.
    let html = render(Case::new(
        HubState::ErrorReading(ApiErrorKind::Busy),
        mixed(),
    ));
    assert!(
        html.contains("Gift note label") && html.contains("Try again"),
        "{html}"
    );
    // The list: a table, a chip per status, a problem line from the fixed table.
    let html = render(Case::new(HubState::List, mixed()));
    assert_eq!(html.matches("<tr class=\"flow-row\"").count(), 7);
    for chip in [
        "On",
        "Off",
        "Needs attention",
        "Awaiting confirmation",
        "Imported and off",
    ] {
        assert!(html.contains(&format!(">{chip}</span>")), "{chip}: {html}");
    }
    assert!(html.contains("the incoming data lacked a value"), "{html}");
    assert!(html.contains("Succeeded, 2023-11-14 22:14 UTC"), "{html}");
    assert!(html.contains("Not read yet"), "{html}");
    assert!(
        html.contains("When &#8220;orders/paid&#8221; arrives from harbor-shop")
            || html.contains("arrives from harbor-shop"),
        "{html}"
    );
}

#[test]
fn pause_unknown_shows_both_buttons_and_running_and_paused_one() {
    for (pause, pause_button, resume_button) in [
        (PauseState::Running, true, false),
        (PauseState::Paused, false, true),
        (PauseState::Unknown, true, true),
    ] {
        let mut case = Case::new(HubState::List, mixed());
        case.pause = pause;
        let html = render(case);
        assert_eq!(
            html.contains("Pause automation"),
            pause_button,
            "{pause:?}: {html}"
        );
        assert_eq!(
            html.contains("Resume automation"),
            resume_button,
            "{pause:?}: {html}"
        );
    }
}

#[test]
fn a_connection_shows_a_chip_its_queue_and_one_of_quarantine_or_release() {
    let mut case = Case::new(HubState::List, mixed());
    case.connections = vec![
        connection("ok", Some(false), Some(2)),
        connection("held", Some(true), Some(1)),
        connection("unread", None, None),
    ];
    let html = render(case);
    assert_eq!(html.matches("Quarantined</span>").count(), 1, "{html}");
    assert!(
        html.contains("2 waiting to be handed to a flow")
            && html.contains("1 waiting to be handed to a flow"),
        "{html}"
    );
    assert!(
        html.contains("aria-label=\"Quarantine ok\"")
            && html.contains("aria-label=\"Quarantine unread\""),
        "{html}"
    );
    assert!(
        html.contains("aria-label=\"Release held\"") && !html.contains("aria-label=\"Release ok\""),
        "{html}"
    );
    assert!(!html.contains("aria-label=\"Quarantine held\""), "{html}");
}

#[test]
fn the_footer_says_what_the_listener_does() {
    let mut case = Case::new(HubState::List, mixed());
    case.hooks = Some(status());
    let html = render(case);
    for want in [
        "Listener: Listening",
        "127.0.0.1:8633",
        "Rejected deliveries: 2",
        "Last verified delivery: 2023-11-14 22:13 UTC",
        "will expire within 15 minutes",
    ] {
        assert!(html.contains(want), "{want}: {html}");
    }
    let mut off = Case::new(HubState::List, mixed());
    off.hooks = Some(HooksStatus::listener_off());
    assert!(render(off).contains("Listener: Not running"));
}

#[test]
fn no_deferred_control_is_drawn() {
    let mut case = Case::new(HubState::List, mixed());
    case.connections = vec![connection("c", Some(false), Some(1))];
    case.hooks = Some(status());
    let html = render(case);
    for deferred in [
        "Cron",
        "Test mode",
        "Turn on automation",
        "Save secret",
        "Test connection",
        "keychain",
        "Import flow",
        "Run now",
    ] {
        assert!(!html.contains(deferred), "{deferred}: {html}");
    }
}

// ---- the corpus -----------------------------------------------------------------------------------

/// Text nodes for the fields of `hooks.status` that the endpoints screen renders (the hub does not draw
/// them): the same fields, drawn as text, are asserted here and again by the endpoints screen's own view.
#[derive(Props, Clone, PartialEq)]
struct StatusDetail {
    topic: DisplayText,
    last_error: DisplayText,
    name: DisplayText,
}

fn status_detail(p: StatusDetail) -> Element {
    rsx! {
        ul {
            li { class: "screen-text", "{p.name}" }
            li { class: "screen-text", "{p.topic}" }
            li { class: "screen-text", "{p.last_error}" }
        }
    }
}

fn mount(case: Case) -> VirtualDom {
    VirtualDom::new_with_props(view, case)
}

#[test]
fn hub_texts_are_inert_for_the_corpus() {
    assert_corpus_inert("FlowRow.name", |t| {
        let mut row = flow("x", "x", true, LastRun::Never);
        row.name = t;
        mount(Case::new(HubState::List, vec![row]))
    });
    assert_corpus_inert("TriggerSummary.connection", |t| {
        let mut row = flow("x", "x", true, LastRun::Never);
        row.triggers[0].connection = Some(t);
        mount(Case::new(HubState::List, vec![row]))
    });
    assert_corpus_inert("TriggerSummary.topic", |t| {
        let mut row = flow("x", "x", true, LastRun::Never);
        row.triggers[0].topic = Some(t);
        row.triggers[0].kind = TriggerKind::Poll;
        mount(Case::new(HubState::List, vec![row]))
    });
    assert_corpus_inert("ConnectionRow.name", |t| {
        let mut view = connection("x", Some(true), Some(1));
        view.row.name = t;
        let mut case = Case::new(HubState::List, vec![]);
        case.connections = vec![view];
        mount(case)
    });
    assert_corpus_inert("ConnectionRow.preset", |t| {
        let mut view = connection("x", Some(false), None);
        view.row.preset = t;
        let mut case = Case::new(HubState::List, vec![]);
        case.connections = vec![view];
        mount(case)
    });
    assert_corpus_inert("Listener.bind", |t| {
        let mut hooks = status();
        hooks.listener.bind = Some(t);
        let mut case = Case::new(HubState::List, vec![]);
        case.hooks = Some(hooks);
        mount(case)
    });
    assert_corpus_inert("HooksStatus.warnings", |t| {
        let mut hooks = status();
        hooks.warnings = vec![t];
        let mut case = Case::new(HubState::List, vec![]);
        case.hooks = Some(hooks);
        mount(case)
    });
    // The delete dialog names the flow.
    assert_corpus_inert("FlowRow.name (delete dialog)", |t| {
        let mut row = flow("x", "x", true, LastRun::Never);
        row.name = t;
        let mut case = Case::new(HubState::List, vec![row.clone()]);
        case.delete_ask = Some(row);
        mount(case)
    });
    // Fields of hooks.status that the endpoints screen draws; here as text nodes.
    let detail = |field: u8| {
        move |t: DisplayText| {
            let blank = display_text("x", 10);
            let mut p = StatusDetail {
                topic: blank.clone(),
                last_error: blank.clone(),
                name: blank,
            };
            match field {
                0 => p.topic = t,
                1 => p.last_error = t,
                _ => p.name = t,
            }
            VirtualDom::new_with_props(status_detail, p)
        }
    };
    assert_corpus_inert("PollerRow.topic", detail(0));
    assert_corpus_inert("PollerRow.last_error", detail(1));
    assert_corpus_inert("HooksConnection.name", detail(2));
    // Keep the poller types in use: a poller row with every field is a valid reply.
    let _ = PollerRow {
        topic: display_text("t", 10),
        role: PollerRole::Poll,
        every_secs: Some(300),
        state: PollerState::NotRunning,
        reason: Some(NotRunningReason::EnginePaused),
        consecutive_failures: 0,
        last_error: None,
        last_success_at: None,
        truncated_runs: 0,
        throttled_runs: 0,
    };
    let _ = Credential::Shared;
}

// ---- the keyboard ---------------------------------------------------------------------------------

#[derive(Props, Clone, PartialEq)]
struct Probe {
    rows: Vec<FlowRow>,
    ask: Option<FlowRow>,
}

/// The hub with a log of the events it sent, written into the page.
fn probe(p: Probe) -> Element {
    let mut log = use_signal(Vec::<HubEvent>::new);
    let text = format!("{:?}", log());
    rsx! {
        HubView {
            state: HubState::List,
            rows: p.rows,
            has_more: false,
            more_connections: false,
            pause: PauseState::Unknown,
            notice: None,
            connections: vec![connection("harbor", Some(false), None)],
            hooks: None,
            delete_ask: p.ask,
            busy: false,
            on_event: move |e| log.write().push(e),
        }
        pre { id: "event-log", "{text}" }
    }
}

fn probe_dom(ask: bool) -> (VirtualDom, Mutations) {
    install_test_converter();
    let rows = vec![
        flow("a", "A", false, LastRun::Never),
        flow("b", "B", true, LastRun::Never),
    ];
    let ask = ask.then(|| rows[0].clone());
    let mut dom = VirtualDom::new_with_props(probe, Probe { rows, ask });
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
fn enter_and_space_press_the_switch() {
    let (mut dom, edits) = probe_dom(false);
    let first = element_id(&edits, "flow-switch-0");
    let second = element_id(&edits, "flow-switch-1");
    dom.runtime()
        .handle_event("keydown", key_event(Key::Enter), first);
    dom.runtime()
        .handle_event("keydown", key_event(Key::Character(" ".into())), second);
    // Off becomes "on", on becomes "off"; the event carries the wanted state, not a flip.
    assert_eq!(
        logged(&mut dom),
        "[Toggle(FlowId(..), true), Toggle(FlowId(..), false)]"
    );
    // Any other key does nothing.
    dom.runtime()
        .handle_event("keydown", key_event(Key::Character("x".into())), first);
    dom.runtime()
        .handle_event("keydown", key_event(Key::Tab), first);
    assert_eq!(logged(&mut dom).matches("Toggle").count(), 2);
}

#[test]
fn escape_closes_the_delete_dialog() {
    let (mut dom, edits) = probe_dom(true);
    let body = element_id(&edits, "flow-delete-body");
    dom.runtime()
        .handle_event("keydown", key_event(Key::Enter), body);
    assert_eq!(
        logged(&mut dom),
        "[]",
        "Enter in the dialog body deletes nothing"
    );
    dom.runtime()
        .handle_event("keydown", key_event(Key::Escape), body);
    assert_eq!(logged(&mut dom), "[CancelDelete]");
    // The dialog has Cancel first and the confirming button last, both real buttons.
    let (dom, _) = probe_dom(true);
    let html = dioxus_ssr::render(&dom);
    let cancel = html.find(">Cancel</button>").expect("cancel");
    let delete = html.find(">Delete flow</button>").expect("delete");
    assert!(cancel < delete, "{html}");
}

#[test]
fn arrows_in_the_list_do_not_toggle_and_do_not_panic_without_focus_handles() {
    let (mut dom, edits) = probe_dom(false);
    let first = element_id(&edits, "flow-switch-0");
    for key in [Key::ArrowDown, Key::ArrowUp, Key::Home, Key::End] {
        dom.runtime().handle_event("keydown", key_event(key), first);
    }
    assert_eq!(logged(&mut dom), "[]");
}

#[test]
fn tab_order_is_the_page_order_of_native_buttons() {
    let mut case = Case::new(HubState::List, mixed()[..2].to_vec());
    case.pause = PauseState::Unknown;
    case.connections = vec![connection("c", Some(true), None)];
    case.has_more = true;
    case.more_connections = true;
    let html = render(case);
    // No button leaves the tab order (no tabindex at all) and none takes a place before another.
    assert!(!html.contains("tabindex"), "{html}");
    let order: Vec<&str> = html
        .split("<button")
        .skip(1)
        .filter_map(|b| {
            b.split_once('>')
                .map(|(_, rest)| rest.split('<').next().unwrap_or(""))
        })
        .collect();
    assert_eq!(
        order,
        [
            "Create a flow",
            "Import a flow\u{2026}",
            "Pause automation",
            "Resume automation",
            "Turn off",
            "Edit",
            "Duplicate",
            "Export",
            "Delete",
            "Turn off",
            "Review and approve",
            "Edit",
            "Duplicate",
            "Export",
            "Delete",
            "Show more flows",
            "Release",
            "Show more connections",
        ]
    );
    for button in html.split("<button").skip(1) {
        let tag = button.split('>').next().unwrap_or("");
        assert!(tag.contains("type=\"button\""), "{tag}");
    }
    // The switch is a plain button whose accessible name holds its visible words, says which row it
    // is, and does not change its role with its state (the chip beside it carries the state).
    assert!(
        !html.contains("role=\"switch\"") && !html.contains("aria-checked"),
        "{html}"
    );
    assert!(
        html.contains(
            "aria-label=\"Turn off flow Print a shipping label for each paid order (row 1)\""
        ),
        "{html}"
    );
    assert!(
        html.contains("aria-label=\"Delete flow Pick list every 15 minutes (row 2)\""),
        "{html}"
    );
}

// ---- the state-holding layer, against the fake daemon ---------------------------------------------

#[derive(Props, Clone)]
struct Drive {
    api: Rc<FakeAutomationApi>,
    events: Vec<HubEvent>,
    /// Start every event at once (each its own task) instead of one after the other.
    concurrent: bool,
}

impl PartialEq for Drive {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.api, &other.api)
            && self.events == other.events
            && self.concurrent == other.concurrent
    }
}

/// The real state layer: read everything, then handle the events in order.
fn drive(p: Drive) -> Element {
    let sig = Sig::new();
    use_hook(move || {
        let api: Rc<dyn reyin_editor_core::screens::AutomationApi> = p.api.clone();
        let events = p.events.clone();
        let concurrent = p.concurrent;
        spawn(async move {
            read_all(api.clone(), sig).await;
            if concurrent {
                for event in events {
                    spawn(handle(api.clone(), sig, event));
                }
                return;
            }
            for event in events {
                handle(api.clone(), sig, event).await;
            }
        });
    });
    hub_element(sig, EventHandler::new(|_| {}))
}

fn settle(api: &Rc<FakeAutomationApi>, events: Vec<HubEvent>) -> String {
    settle_with(api, events, false)
}

/// [`settle`] with every event started at once, so reads that yield can overlap.
fn settle_overlapping(api: &Rc<FakeAutomationApi>, events: Vec<HubEvent>) -> String {
    settle_with(api, events, true)
}

fn settle_with(api: &Rc<FakeAutomationApi>, events: Vec<HubEvent>, concurrent: bool) -> String {
    let mut dom = VirtualDom::new_with_props(
        drive,
        Drive {
            api: api.clone(),
            events,
            concurrent,
        },
    );
    dom.rebuild_in_place();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        for _ in 0..40 {
            let _ = tokio::time::timeout(std::time::Duration::from_millis(5), dom.wait_for_work())
                .await;
            dom.render_immediate(&mut Mutations::default());
        }
    });
    dioxus_ssr::render(&dom)
}

fn scripted() -> Rc<FakeAutomationApi> {
    let api = Rc::new(FakeAutomationApi::new());
    api.hub().script(|s| {
        let mut waiting = flow(
            "w",
            "Waits",
            true,
            run(RunState::AwaitingConfirmation, None),
        );
        waiting.approved = true;
        let mut unapproved = flow("u", "Unapproved", false, LastRun::Never);
        unapproved.approved = false;
        s.flows = vec![
            flow("a", "Alpha", false, run(RunState::Succeeded, None)),
            waiting,
            unapproved,
        ];
        s.connections = vec![
            (connection("harbor", None, None).row, false),
            (connection("old", None, None).row, true),
        ];
        let mut hooks = status();
        hooks.connections[0].id = ConnectionName::new("harbor".into());
        s.hooks = Ok(hooks);
        s.needs_approval = vec![FlowId::new("u".into())];
    });
    api
}

#[test]
fn the_hub_reads_flows_runs_connections_and_the_footer() {
    let api = scripted();
    let html = settle(&api, vec![]);
    for want in [
        "Alpha",
        "Waits",
        "Succeeded, 2023-11-14 22:14 UTC",
        "Awaiting confirmation",
        "Imported and off",
        "harbor",
        "Listener: Listening",
        "Release old",
    ] {
        assert!(html.contains(want), "{want}: {html}");
    }
    // The queue of a connection comes from hooks.status, its quarantine from connection.get.
    assert!(html.contains("3 waiting to be handed to a flow"), "{html}");
    let calls = api.hub().calls();
    assert_eq!(
        calls[0],
        HubCall::ListFlows {
            limit: 25,
            continued: false
        }
    );
    assert_eq!(
        calls.iter().filter(|c| **c == HubCall::LastRun).count(),
        3,
        "one history read per visible row"
    );
    assert_eq!(
        calls
            .iter()
            .filter(|c| **c == HubCall::ConnectionQuarantined)
            .count(),
        2
    );
    // The read stops at the first transport error but keeps the rows.
    let api = scripted();
    api.hub().script(|s| {
        s.failing = vec![(
            reyin_editor_core::screens::automation::hub::HubCallKind::LastRun,
            reyin_editor_core::screens::ApiError::new(ApiErrorKind::Transport),
        )];
    });
    let html = settle(&api, vec![]);
    assert!(
        html.contains("Alpha") && html.contains("Not read yet"),
        "{html}"
    );
    assert_eq!(
        api.hub()
            .calls()
            .iter()
            .filter(|c| **c == HubCall::LastRun)
            .count(),
        1,
        "stopped at the first"
    );
    // The first read failing is the error state with Try again; Try again reads again.
    let api = scripted();
    api.hub().script(|s| {
        s.failing = vec![(
            reyin_editor_core::screens::automation::hub::HubCallKind::ListFlows,
            reyin_editor_core::screens::ApiError::new(ApiErrorKind::Transport),
        )];
    });
    let html = settle(&api, vec![]);
    assert!(
        html.contains("Try again") && html.contains(ApiErrorKind::Transport.sentence()),
        "{html}"
    );
}

#[test]
fn events_become_calls_and_fixed_sentences() {
    let a = FlowId::new("a".into());
    let u = FlowId::new("u".into());
    // Turn a flow on: the call is made and the row changes.
    let api = scripted();
    let html = settle(&api, vec![HubEvent::Toggle(a.clone(), true)]);
    assert!(html.contains("The flow is on."), "{html}");
    assert!(api.hub().calls().contains(&HubCall::SetEnabled(true)));
    // An unapproved flow: the refusal says why, in a fixed sentence.
    let html = settle(&api, vec![HubEvent::Toggle(u, true)]);
    assert!(
        html.contains("needs your approval before it can be turned on"),
        "{html}"
    );
    // Delete: nothing is sent until the dialog was asked and confirmed.
    let api = scripted();
    settle(&api, vec![HubEvent::ConfirmDelete]);
    assert!(!api.hub().calls().contains(&HubCall::DeleteFlow));
    let html = settle(
        &api,
        vec![
            HubEvent::AskDelete(a.clone()),
            HubEvent::CancelDelete,
            HubEvent::ConfirmDelete,
        ],
    );
    assert!(
        !api.hub().calls().contains(&HubCall::DeleteFlow) && html.contains("Alpha"),
        "{html}"
    );
    let html = settle(&api, vec![HubEvent::AskDelete(a), HubEvent::ConfirmDelete]);
    assert!(api.hub().calls().contains(&HubCall::DeleteFlow));
    assert!(
        html.contains("The flow was deleted. Its run history is kept.") && !html.contains("Alpha"),
        "{html}"
    );
    // Pause, then Resume (confirmed by the host): the buttons follow what happened.
    let api = scripted();
    let html = settle(&api, vec![HubEvent::Pause]);
    assert!(
        html.contains("Automation is paused")
            && html.contains("Resume automation")
            && !html.contains("Pause automation"),
        "{html}"
    );
    let html = settle(&api, vec![HubEvent::Pause, HubEvent::Resume]);
    assert!(
        html.contains("Automation runs again.")
            && html.contains("Pause automation")
            && !html.contains("Resume automation"),
        "{html}"
    );
    // A declined confirmation changes nothing and says so.
    let api = scripted();
    api.hub().script(|s| s.declines = true);
    let html = settle(&api, vec![HubEvent::Pause, HubEvent::Resume]);
    assert!(
        html.contains("Nothing was changed.") && html.contains("Resume automation"),
        "{html}"
    );
    // Quarantine and release.
    let api = scripted();
    let html = settle(
        &api,
        vec![HubEvent::Quarantine(ConnectionName::new("harbor".into()))],
    );
    assert!(
        html.contains("Release harbor") && html.contains("The connection is quarantined."),
        "{html}"
    );
    let html = settle(
        &api,
        vec![HubEvent::Release(ConnectionName::new("old".into()))],
    );
    assert!(
        html.contains("Quarantine old") && html.contains("The connection delivers again."),
        "{html}"
    );
    // A failed call shows the fixed sentence of its kind, nothing else.
    let api = scripted();
    api.hub().script(|s| {
        s.failing = vec![(
            reyin_editor_core::screens::automation::hub::HubCallKind::Pause,
            reyin_editor_core::screens::ApiError::new(ApiErrorKind::Busy),
        )];
    });
    let html = settle(&api, vec![HubEvent::Pause]);
    assert!(html.contains(ApiErrorKind::Busy.sentence()), "{html}");
}

#[test]
fn a_hostile_fake_daemon_draws_only_text() {
    for index in 0..reyin_editor_core::screens::corpus::XSS_CORPUS.len() {
        let api = Rc::new(FakeAutomationApi::hostile(index));
        let html = settle(&api, vec![]);
        for banned in ["<script", "<img", "<svg", "<iframe", "<style", "<a href"] {
            assert!(
                !html.contains(banned),
                "{banned} in corpus string #{index}: {html}"
            );
        }
    }
}

#[test]
fn the_hub_component_reads_through_the_installed_host() {
    fn app() -> Element {
        rsx! { FlowsHub {} }
    }
    let api = scripted();
    host::install(Host {
        batch: Rc::new(FakeBatchApi::new()),
        automation: api.clone(),
    });
    let mut dom = VirtualDom::new(app);
    dom.rebuild_in_place();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        for _ in 0..40 {
            let _ = tokio::time::timeout(std::time::Duration::from_millis(5), dom.wait_for_work())
                .await;
            dom.render_immediate(&mut Mutations::default());
        }
    });
    let html = dioxus_ssr::render(&dom);
    host::uninstall();
    assert!(html.contains("Alpha") && html.contains("harbor"), "{html}");
    // Without a host it draws nothing.
    let mut dom = VirtualDom::new(app);
    dom.rebuild_in_place();
    assert!(dioxus_ssr::render(&dom).is_empty());
}

#[test]
fn thirty_connections_are_all_reachable() {
    let api = Rc::new(FakeAutomationApi::new());
    api.hub().script(|s| {
        s.flows = vec![flow("a", "Alpha", true, LastRun::Never)];
        s.connections = (1..=30)
            .map(|i| (connection(&format!("conn{i:02}"), None, None).row, i == 30))
            .collect();
    });
    let html = settle(&api, vec![]);
    assert!(
        html.contains("conn25") && !html.contains("conn26"),
        "{html}"
    );
    assert!(html.contains("Show more connections"), "{html}");
    let html = settle(&api, vec![HubEvent::MoreConnections]);
    assert!(
        html.contains("conn30") && html.contains("Release conn30"),
        "{html}"
    );
    assert!(!html.contains("Show more connections"), "{html}");
    let calls = api.hub().calls();
    assert_eq!(
        calls
            .iter()
            .filter(|c| **c == HubCall::ListConnections)
            .count(),
        3,
        "two reads in the second run, one in the first"
    );
    // Pages are never longer than the screen's page size, and Quarantine reaches the last one.
    let html = settle(
        &api,
        vec![
            HubEvent::MoreConnections,
            HubEvent::Quarantine(ConnectionName::new("conn29".into())),
        ],
    );
    assert!(
        html.contains("Release conn29") && html.contains("The connection is quarantined."),
        "{html}"
    );
}

#[test]
fn the_footer_warns_about_deliveries_that_will_expire() {
    let mut case = Case::new(HubState::List, mixed());
    case.hooks = Some(status());
    let html = render(case);
    assert!(
        html.contains(
            "2 recorded deliveries will expire before they are printed and then be dropped"
        ),
        "{html}"
    );
    let mut quiet = status();
    quiet.held_expiring = 0;
    let mut case = Case::new(HubState::List, mixed());
    case.hooks = Some(quiet);
    assert!(!render(case).contains("will expire before"));
    let mut one = status();
    one.held_expiring = 1;
    let mut case = Case::new(HubState::List, mixed());
    case.hooks = Some(one);
    assert!(render(case).contains("1 recorded delivery will expire before it is printed"));
}

#[test]
fn an_unknown_outcome_says_so_and_a_double_read_adds_rows_once() {
    use reyin_editor_core::screens::automation::hub::HubCallKind;
    let api = scripted();
    api.hub().script(|s| {
        s.failing = vec![(
            HubCallKind::Pause,
            reyin_editor_core::screens::ApiError::new(ApiErrorKind::UnknownOutcome),
        )];
    });
    let html = settle(&api, vec![HubEvent::Pause]);
    assert!(
        html.contains("Reyin could not confirm that this worked"),
        "{html}"
    );
    // The state does not claim the pause happened.
    assert!(
        !html.contains("Automation is paused. Nothing starts"),
        "{html}"
    );
    let api = scripted();
    let html = settle(&api, vec![HubEvent::Read, HubEvent::Read]);
    assert_eq!(html.matches("<tr class=\"flow-row\"").count(), 3, "{html}");
}

#[test]
fn the_pause_state_comes_from_automation_status_with_a_fallback() {
    use reyin_editor_core::screens::automation::hub::HubCallKind;
    // Paused at the daemon (set from outside this session): only Resume, no "cannot tell" note.
    let api = scripted();
    api.hub().script(|s| s.paused = true);
    let html = settle(&api, vec![]);
    assert!(
        html.contains("Resume automation") && !html.contains("Pause automation"),
        "{html}"
    );
    assert!(!html.contains("cannot tell"), "{html}");
    assert!(api.hub().calls().contains(&HubCall::AutomationStatus));
    // Running at the daemon: only Pause.
    let api = scripted();
    let html = settle(&api, vec![]);
    assert!(
        html.contains("Pause automation") && !html.contains("Resume automation"),
        "{html}"
    );
    // A daemon without the read: unknown, both buttons...
    let api = scripted();
    api.hub().script(|s| {
        s.failing = vec![(
            HubCallKind::AutomationStatus,
            reyin_editor_core::screens::ApiError::new(ApiErrorKind::Refused),
        )];
    });
    let html = settle(&api, vec![]);
    assert!(
        html.contains("Pause automation")
            && html.contains("Resume automation")
            && html.contains("cannot tell"),
        "{html}"
    );
    // ...unless a poller says the engine is paused.
    let api = scripted();
    api.hub().script(|s| {
        s.failing = vec![(
            HubCallKind::AutomationStatus,
            reyin_editor_core::screens::ApiError::new(ApiErrorKind::Refused),
        )];
        if let Ok(hooks) = &mut s.hooks {
            hooks.connections[0].polling = vec![paused_poller()];
        }
    });
    let html = settle(&api, vec![]);
    assert!(
        html.contains("Resume automation") && !html.contains("Pause automation"),
        "{html}"
    );
}

fn paused_poller() -> PollerRow {
    PollerRow {
        topic: display_text("orders", 80),
        role: PollerRole::Poll,
        every_secs: None,
        state: PollerState::NotRunning,
        reason: Some(NotRunningReason::EnginePaused),
        consecutive_failures: 0,
        last_error: None,
        last_success_at: None,
        truncated_runs: 0,
        throttled_runs: 0,
    }
}

#[test]
fn two_overlapping_reads_of_the_next_page_read_it_once() {
    // The daemon takes a moment to answer, and the person presses "Show more connections" twice.
    // The second press is ignored while the first read is in flight (the `reading` guard), and a
    // page that arrived twice would add each connection once anyway (the merge by name).
    let api = Rc::new(FakeAutomationApi::new());
    api.hub().script(|s| {
        s.flows = vec![flow("a", "Alpha", true, LastRun::Never)];
        s.connections = (1..=30)
            .map(|i| (connection(&format!("conn{i:02}"), None, None).row, false))
            .collect();
        s.yields = true;
    });
    let html = settle_overlapping(
        &api,
        vec![HubEvent::MoreConnections, HubEvent::MoreConnections],
    );
    assert!(html.contains("conn30"), "{html}");
    let reads = api
        .hub()
        .calls()
        .iter()
        .filter(|c| **c == HubCall::ListConnections)
        .count();
    assert_eq!(reads, 2, "the first page and one more, not two more");
    assert_eq!(
        html.matches("<li class=\"conn-line\"").count(),
        30,
        "{html}"
    );
}
