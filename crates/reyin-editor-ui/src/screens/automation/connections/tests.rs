//! Tests of the Connections screen: every state it can reach has a golden HTML, every
//! text field of the service goes through the XSS corpus, nothing on the screen can change a
//! connection or a secret, the keyboard paths work, and the state-holding layer turns actions into
//! reads on the fake daemon. One golden per state (the DOM does not differ between the light and
//! dark themes); regenerate with `REYIN_BLESS=1`.

use super::{ConnectionsView, Sig, connections_element, handle, read_all};
use crate::corpus_harness::assert_corpus_inert;
use crate::inspector_tests::{element_id, install_test_converter, key_event};
use dioxus::dioxus_core::Mutations;
use dioxus::prelude::*;
use reyin_editor_core::screens::automation::connections::{
    ConnectionDetail, ConnectionsCall, DetailParts,
};
use reyin_editor_core::screens::automation::connections_model::{
    ConnectionsAction, ConnectionsState, Detail,
};
use reyin_editor_core::screens::automation::hub::{
    ConnectionName, ConnectionRow, HooksConnection, HooksStatus, ListenerState, Rejected,
};
use reyin_editor_core::screens::automation::model::ConnectionView;
use reyin_editor_core::screens::fakes::FakeAutomationApi;
use reyin_editor_core::screens::{ApiError, ApiErrorKind, AutomationApi, display_text};
use std::path::PathBuf;
use std::rc::Rc;

// ---- the cases ----------------------------------------------------------------------------------

#[derive(Props, Clone, PartialEq)]
struct Case {
    state: ConnectionsState,
    rows: Vec<ConnectionView>,
    more: bool,
    detail: Detail,
}

impl Case {
    fn new(state: ConnectionsState, rows: Vec<ConnectionView>) -> Self {
        Self {
            state,
            rows,
            more: false,
            detail: Detail::Closed,
        }
    }
}

fn view(case: Case) -> Element {
    rsx! {
        ConnectionsView {
            state: case.state,
            rows: case.rows,
            more: case.more,
            detail: case.detail,
            on_event: |_| {},
        }
    }
}

fn render(case: Case) -> String {
    let mut dom = VirtualDom::new_with_props(view, case);
    dom.rebuild_in_place();
    dioxus_ssr::render(&dom)
}

fn name(text: &str) -> ConnectionName {
    ConnectionName::new(text.to_owned())
}

fn row(
    id: &str,
    preset: &str,
    present: bool,
    quarantined: Option<bool>,
    queue: Option<u64>,
) -> ConnectionView {
    ConnectionView {
        row: ConnectionRow {
            id: name(id),
            name: display_text(id, 80),
            preset: display_text(preset, 80),
            secret_present: present,
            flows: 2,
        },
        quarantined,
        queue_depth: queue,
        queue_capped: false,
    }
}

/// Three connections: secret missing, ready, quarantined.
fn mixed() -> Vec<ConnectionView> {
    vec![
        row("harbor-shop", "shopify", false, Some(false), None),
        row("harbor-woo", "woocommerce", true, Some(false), None),
        row("rates-api", "http", true, Some(true), Some(3)),
    ]
}

fn detail(
    id: &str,
    present: &[(&str, bool)],
    hosts: &[&str],
    quarantined: Option<bool>,
) -> ConnectionDetail {
    ConnectionDetail::from_parts(
        name(id),
        &DetailParts {
            credentials_unreported: false,
            name: id,
            preset: "shopify",
            route: &format!("POST /hooks/{id}"),
            topics: &["print-paid-orders", "pick-list-weekly"],
            credentials: present,
            hosts,
            quarantined,
        },
    )
}

fn open(id: &str, d: ConnectionDetail) -> Detail {
    assert_eq!(d.id, name(id));
    Detail::Shown(Box::new(d))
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

fn cases() -> Vec<(&'static str, Case)> {
    let hostile = "<img src=x onerror=alert(1)> Order & \"quotes\" 'q'";
    let mut list = Case::new(ConnectionsState::List, mixed());
    list.more = true;
    let mut secret_missing = Case::new(ConnectionsState::List, mixed());
    secret_missing.detail = open(
        "harbor-shop",
        detail(
            "harbor-shop",
            &[("signing", true), ("api", false)],
            &[],
            Some(false),
        ),
    );
    let mut secret_present = Case::new(ConnectionsState::List, mixed());
    secret_present.detail = open(
        "harbor-woo",
        detail(
            "harbor-woo",
            &[("signing", true)],
            &["harborpine-store.example"],
            Some(false),
        ),
    );
    let mut quarantined = Case::new(ConnectionsState::List, mixed());
    quarantined.detail = open("rates-api", detail("rates-api", &[], &[], Some(true)));
    let mut loading_detail = Case::new(ConnectionsState::List, mixed());
    loading_detail.detail = Detail::Loading(name("harbor-woo"));
    let mut failed_detail = Case::new(ConnectionsState::List, mixed());
    failed_detail.detail = Detail::Failed(name("harbor-woo"), ApiErrorKind::NotFound);
    let hostile_rows = vec![row(hostile, hostile, true, Some(true), Some(1))];
    let mut hostile_case = Case::new(ConnectionsState::List, hostile_rows);
    hostile_case.detail = Detail::Shown(Box::new(ConnectionDetail::from_parts(
        name(hostile),
        &DetailParts {
            credentials_unreported: false,
            name: hostile,
            preset: hostile,
            route: hostile,
            topics: &[hostile],
            credentials: &[(hostile, false)],
            hosts: &[hostile],
            quarantined: Some(true),
        },
    )));
    let mut error_rows = Case::new(ConnectionsState::ErrorReading(ApiErrorKind::Busy), mixed());
    error_rows.more = true;
    vec![
        ("list", list),
        ("loading", Case::new(ConnectionsState::Loading, vec![])),
        ("empty", Case::new(ConnectionsState::Empty, vec![])),
        (
            "error-first-read",
            Case::new(ConnectionsState::ErrorReading(ApiErrorKind::Limit), vec![]),
        ),
        ("error-rows-kept", error_rows),
        ("offline", Case::new(ConnectionsState::Offline, mixed())),
        ("detail-secret-missing", secret_missing),
        ("detail-secret-present", secret_present),
        ("detail-quarantined", quarantined),
        ("detail-loading", loading_detail),
        ("detail-failed", failed_detail),
        ("hostile-names", hostile_case),
    ]
}

#[test]
fn golden_connections_states() {
    for (label, case) in cases() {
        golden(&format!("connections-{label}"), &render(case));
    }
    // A golden shows the hostile name escaped, never as markup.
    let (_, hostile) = cases()
        .into_iter()
        .find(|(l, _)| *l == "hostile-names")
        .expect("the hostile case");
    let html = render(hostile);
    assert!(
        html.contains("&#60;img src=x onerror=alert(1)&#62;"),
        "{html}"
    );
    assert!(!html.contains("<img"), "{html}");
}

// ---- states -------------------------------------------------------------------------------------

#[test]
fn every_state_draws_its_reason_and_the_right_actions() {
    let buttons = |html: &str| html.matches("<button").count();
    // Loading: the reason, no list, no guide.
    let html = render(Case::new(ConnectionsState::Loading, vec![]));
    assert!(
        html.contains("Reading connections from the background service"),
        "{html}"
    );
    assert!(
        !html.contains("conn-items") && !html.contains("How to set up"),
        "{html}"
    );
    assert_eq!(buttons(&html), 0);
    // No connections: the guidance and one button, Check again (the guide's last step says so).
    let html = render(Case::new(ConnectionsState::Empty, vec![]));
    assert!(html.contains("No connections are set up yet"), "{html}");
    assert!(
        html.contains("How to set up a connection") && html.contains("reyind.toml"),
        "{html}"
    );
    assert_eq!(buttons(&html), 1);
    assert!(html.contains(">Check again</button>"), "{html}");
    // Error: the fixed sentence of its kind, Try again, and the rows stay.
    let html = render(Case::new(
        ConnectionsState::ErrorReading(ApiErrorKind::Busy),
        mixed(),
    ));
    assert!(
        html.contains("role=\"alert\"") && html.contains(ApiErrorKind::Busy.sentence()),
        "{html}"
    );
    assert!(
        html.contains(">Try again</button>") && html.contains("harbor-woo"),
        "{html}"
    );
    // Offline: the list is hidden; the reason and Check again.
    let html = render(Case::new(ConnectionsState::Offline, mixed()));
    assert!(
        html.contains("could not reach its background service"),
        "{html}"
    );
    assert!(html.contains(">Check again</button>"), "{html}");
    assert!(
        !html.contains("harbor-woo") && !html.contains("conn-items"),
        "{html}"
    );
    assert_eq!(buttons(&html), 1);
    // The list: a row per connection, chips from facts, the read-only note and the guide.
    let html = render(Case::new(ConnectionsState::List, mixed()));
    assert_eq!(html.matches("class=\"conn-row\"").count(), 3, "{html}");
    // The loaded list can be read again too (the guide says "then check again here").
    assert!(html.contains(">Check again</button>"), "{html}");
    // A missing secret is said once per row: by its chip.
    let at = |id: &str| html.find(id).expect("a row");
    let first = &html[at("conn-row-0")..at("conn-row-1")];
    assert_eq!(first.matches("Secret missing").count(), 1, "{first}");
    for want in [
        "Secret missing",
        "Ready",
        "Quarantined",
        "Used by 2 flows",
        "Secret present",
        "cannot change them",
    ] {
        assert!(html.contains(want), "{want}: {html}");
    }
}

#[test]
fn a_detail_shows_secrets_as_present_or_missing_and_hosts_as_reported() {
    let mut case = Case::new(ConnectionsState::List, mixed());
    case.detail = open(
        "harbor-shop",
        detail(
            "harbor-shop",
            &[("signing", true), ("api", false)],
            &[],
            Some(false),
        ),
    );
    let html = render(case);
    assert!(html.contains("signing</span> \u{2013} present"), "{html}");
    assert!(html.contains("api</span> \u{2013} missing"), "{html}");
    assert!(html.contains("\u{2013} missing"), "{html}");
    // The chips of the open connection: a missing credential is Secret missing, never Ready.
    let pane = &html[html.find("id=\"conn-detail\"").expect("the pane")..];
    assert!(
        pane.contains("Secret missing") && !pane.contains("chip-on"),
        "{pane}"
    );
    // An empty address list is "not reported", never "none".
    assert!(
        html.contains("does not report the allowed addresses in this version"),
        "{html}"
    );
    assert!(
        !html.to_ascii_lowercase().contains("none allowed"),
        "{html}"
    );
    // The preset note is fixed, and no badge says verified.
    assert!(html.contains("only the signature check"), "{html}");
    assert!(!html.to_ascii_lowercase().contains("verified"), "{html}");
    // Reported addresses are listed.
    let mut case = Case::new(ConnectionsState::List, mixed());
    case.detail = open(
        "harbor-woo",
        detail(
            "harbor-woo",
            &[("signing", true)],
            &["harborpine-store.example"],
            Some(false),
        ),
    );
    let html = render(case);
    assert!(
        html.contains("harborpine-store.example") && !html.contains("does not report"),
        "{html}"
    );
    assert!(html.contains("Ready"), "{html}");
    // A quarantined connection points to the Flows tab and shows its queue; it has no
    // Release or Quarantine button here.
    let mut case = Case::new(ConnectionsState::List, mixed());
    case.detail = open("rates-api", detail("rates-api", &[], &[], Some(true)));
    let html = render(case);
    assert!(html.contains("3 waiting to be handed to a flow"), "{html}");
    assert!(html.contains(">Go to Flows</button>"), "{html}");
    assert!(
        !html.contains(">Release") && !html.contains(">Quarantine<"),
        "{html}"
    );
}

#[test]
fn no_write_control_is_drawn() {
    // Across every golden state: the only buttons are the ones that read or move on the screen.
    let allowed = [
        "Try again",
        "Check again",
        "Show more connections",
        "Close details",
        "Go to Flows",
    ];
    for (label, case) in cases() {
        let html = render(case);
        for button in html.split("<button").skip(1) {
            let (tag, rest) = button.split_once('>').expect("a tag");
            assert!(tag.contains("type=\"button\""), "{label}: {tag}");
            let text = rest.split('<').next().unwrap_or("");
            let row = tag.contains("class=\"conn-row\"");
            assert!(
                row || allowed.contains(&text),
                "{label}: unexpected button {text:?}"
            );
        }
        // No form control at all: no input, textarea, select, form, password field.
        for control in [
            "<input",
            "<textarea",
            "<select",
            "<form",
            "type=\"password\"",
        ] {
            assert!(!html.contains(control), "{label}: {control}");
        }
    }
}

// ---- hostile text -------------------------------------------------------------------------------

fn mount(case: Case) -> VirtualDom {
    VirtualDom::new_with_props(view, case)
}

fn shown(d: ConnectionDetail) -> Case {
    let id = d.id.as_str().to_owned();
    let mut case = Case::new(
        ConnectionsState::List,
        vec![row(&id, "x", true, Some(false), None)],
    );
    case.detail = Detail::Shown(Box::new(d));
    case
}

#[test]
fn connection_texts_are_inert_for_the_corpus() {
    let base = || detail("c", &[("signing", true)], &["a.example"], Some(true));
    assert_corpus_inert("ConnectionDetail.name", |t| {
        let mut d = base();
        d.name = t;
        mount(shown(d))
    });
    assert_corpus_inert("ConnectionDetail.preset", |t| {
        let mut d = base();
        d.preset = t;
        mount(shown(d))
    });
    assert_corpus_inert("ConnectionDetail.route", |t| {
        let mut d = base();
        d.route = t;
        mount(shown(d))
    });
    assert_corpus_inert("ConnectionDetail.topics", |t| {
        let mut d = base();
        d.topics = vec![t];
        mount(shown(d))
    });
    assert_corpus_inert("ConnectionDetail.egress_hosts HostsLine.Listed", |t| {
        let mut d = base();
        d.egress_hosts = vec![t];
        mount(shown(d))
    });
    assert_corpus_inert("CredentialStatus.label", |t| {
        let mut d = base();
        d.credentials[0].label = t;
        mount(shown(d))
    });
    // The list's own texts, drawn by this screen.
    assert_corpus_inert("ConnectionRow.name (connections list)", |t| {
        let mut v = row("x", "x", true, Some(true), Some(1));
        v.row.name = t;
        mount(Case::new(ConnectionsState::List, vec![v]))
    });
    assert_corpus_inert("ConnectionRow.preset (connections list)", |t| {
        let mut v = row("x", "x", true, Some(true), Some(1));
        v.row.preset = t;
        mount(Case::new(ConnectionsState::List, vec![v]))
    });
}

// ---- the keyboard -------------------------------------------------------------------------------

#[derive(Props, Clone, PartialEq)]
struct Probe {
    open: bool,
}

/// The screen with a log of the actions it sent, written into the page.
fn probe(p: Probe) -> Element {
    let mut log = use_signal(Vec::<ConnectionsAction>::new);
    let text = format!("{:?}", log());
    let detail = if p.open {
        open(
            "harbor-woo",
            detail("harbor-woo", &[("signing", true)], &[], Some(false)),
        )
    } else {
        Detail::Closed
    };
    rsx! {
        ConnectionsView {
            state: ConnectionsState::List,
            rows: mixed(),
            more: true,
            detail,
            on_event: move |e| log.write().push(e),
        }
        pre { id: "event-log", "{text}" }
    }
}

fn probe_dom(open: bool) -> (VirtualDom, Mutations) {
    install_test_converter();
    let mut dom = VirtualDom::new_with_props(probe, Probe { open });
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
fn enter_and_space_open_a_row() {
    let (mut dom, edits) = probe_dom(false);
    let first = element_id(&edits, "conn-row-0");
    let second = element_id(&edits, "conn-row-1");
    dom.runtime()
        .handle_event("keydown", key_event(Key::Enter), first);
    dom.runtime()
        .handle_event("keydown", key_event(Key::Character(" ".into())), second);
    assert_eq!(
        logged(&mut dom),
        "[Open(ConnectionName(..)), Open(ConnectionName(..))]"
    );
    // Any other key does nothing: arrows only move the keyboard, they open nothing.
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
    assert_eq!(logged(&mut dom).matches("Open").count(), 2);
}

#[test]
fn escape_returns_to_the_list() {
    let (mut dom, edits) = probe_dom(true);
    let two = element_id(&edits, "conn-two");
    dom.runtime()
        .handle_event("keydown", key_event(Key::Enter), two);
    assert_eq!(logged(&mut dom), "[]", "Enter in the screen does nothing");
    dom.runtime()
        .handle_event("keydown", key_event(Key::Escape), two);
    assert_eq!(logged(&mut dom), "[Close]");
    // With nothing open, Escape does nothing.
    let (mut dom, edits) = probe_dom(false);
    let two = element_id(&edits, "conn-two");
    dom.runtime()
        .handle_event("keydown", key_event(Key::Escape), two);
    assert_eq!(logged(&mut dom), "[]");
}

#[test]
fn tab_order_is_the_page_order_of_native_buttons() {
    let mut case = Case::new(ConnectionsState::List, mixed());
    case.more = true;
    case.detail = open("rates-api", detail("rates-api", &[], &[], Some(true)));
    let html = render(case);
    assert!(!html.contains("tabindex"), "{html}");
    let order: Vec<String> = html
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
        .collect();
    assert_eq!(
        order,
        [
            "Check again",
            "Open connection harbor-shop (row 1)",
            "Open connection harbor-woo (row 2)",
            "Open connection rates-api (row 3)",
            "Show more connections",
            "Close details",
            "Go to Flows",
        ]
    );
    for button in html.split("<button").skip(1) {
        let tag = button.split('>').next().unwrap_or("");
        assert!(tag.contains("type=\"button\""), "{tag}");
    }
    // The open row says so, and only that row.
    assert_eq!(html.matches("aria-current=\"true\"").count(), 1, "{html}");
}

// ---- the state-holding layer, against the fake daemon ---------------------------------------------

#[derive(Props, Clone)]
struct Drive {
    api: Rc<FakeAutomationApi>,
    actions: Vec<ConnectionsAction>,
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

/// The real state layer: read everything, then handle the actions in order.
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
    connections_element(sig, EventHandler::new(|_| {}))
}

fn settle(
    api: &Rc<FakeAutomationApi>,
    actions: Vec<ConnectionsAction>,
    concurrent: bool,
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
    let views = mixed();
    api.hub().script(|s| {
        s.connections = views
            .iter()
            .map(|v| (v.row.clone(), v.quarantined == Some(true)))
            .collect();
        let mut hooks = HooksStatus::listener_off();
        hooks.listener.state = ListenerState::Listening;
        hooks.connections = vec![HooksConnection {
            id: name("rates-api"),
            name: display_text("rates-api", 80),
            last_verified_at: None,
            accepted: 0,
            duplicate: 0,
            rejected: Rejected::default(),
            secret_ok: true,
            queue_depth: 3,
            queue_depth_capped: false,
            expiring_soon: 0,
            clock_skew_ms: None,
            polling: Vec::new(),
            credential: None,
        }];
        s.hooks = Ok(hooks);
    });
    api.connections().script(|s| {
        s.details = vec![
            detail("harbor-shop", &[("signing", false)], &[], Some(false)),
            detail(
                "harbor-woo",
                &[("signing", true)],
                &["harborpine-store.example"],
                Some(false),
            ),
            detail("rates-api", &[], &[], Some(true)),
        ];
    });
    api
}

#[test]
fn the_screen_reads_the_list_the_queue_and_one_connection() {
    let api = scripted();
    let html = settle(&api, vec![], false);
    for want in [
        "harbor-shop",
        "harbor-woo",
        "rates-api",
        "Secret missing",
        "Ready",
        "Quarantined",
    ] {
        assert!(html.contains(want), "{want}: {html}");
    }
    assert!(!html.contains("conn-detail"), "nothing is open: {html}");
    // Opening reads that one connection and shows it.
    let html = settle(
        &api,
        vec![ConnectionsAction::Open(name("harbor-woo"))],
        false,
    );
    assert!(
        html.contains("harborpine-store.example") && html.contains("Messages arrive at"),
        "{html}"
    );
    let calls = api.connections().calls();
    assert_eq!(calls, [ConnectionsCall::Detail], "one detail read");
    // The hub's reads are the only others: the list, the row's quarantine, the status. The first
    // `settle` made its own reads on the shared fake; count the list reads of both.
    let hub = api.hub().calls();
    assert!(hub.len() >= 6, "{hub:?}");
    // Close hides it; a name that is not in the list opens nothing and makes no call.
    let html = settle(
        &api,
        vec![
            ConnectionsAction::Open(name("harbor-woo")),
            ConnectionsAction::Close,
        ],
        false,
    );
    assert!(!html.contains("conn-detail"), "{html}");
    let before = api.connections().calls().len();
    let _ = settle(&api, vec![ConnectionsAction::Open(name("zzz"))], false);
    assert_eq!(api.connections().calls().len(), before);
}

#[test]
fn errors_are_fixed_sentences_and_try_again_reads_again() {
    // The first read fails with a refusal: the sentence and Try again.
    let api = scripted();
    api.hub().script(|s| {
        s.failing = vec![(
            reyin_editor_core::screens::automation::hub::HubCallKind::ListConnections,
            ApiError::new(ApiErrorKind::Refused),
        )];
    });
    let html = settle(&api, vec![], false);
    assert!(
        html.contains(ApiErrorKind::Refused.sentence()) && html.contains("Try again"),
        "{html}"
    );
    // The service cannot be reached: the offline state and Check again.
    let api = scripted();
    api.hub().script(|s| {
        s.failing = vec![(
            reyin_editor_core::screens::automation::hub::HubCallKind::ListConnections,
            ApiError::new(ApiErrorKind::Transport),
        )];
    });
    let html = settle(&api, vec![], false);
    assert!(
        html.contains("Check again") && !html.contains("conn-items"),
        "{html}"
    );
    // It comes back: Check again reads the list.
    api.hub().script(|s| s.failing.clear());
    let html = settle(&api, vec![ConnectionsAction::Reload], false);
    assert!(html.contains("harbor-woo"), "{html}");
    // A detail that fails shows the fixed sentence of its kind and Try again.
    let api = scripted();
    api.connections()
        .script(|s| s.failing = Some(ApiError::new(ApiErrorKind::Busy)));
    let html = settle(
        &api,
        vec![ConnectionsAction::Open(name("harbor-woo"))],
        false,
    );
    assert!(html.contains(ApiErrorKind::Busy.sentence()), "{html}");
    // No connection at all: the guidance.
    let api = Rc::new(FakeAutomationApi::new());
    let html = settle(&api, vec![], false);
    assert!(
        html.contains("No connections are set up yet") && html.contains("reyind.toml"),
        "{html}"
    );
}

#[test]
fn a_late_answer_for_another_connection_is_dropped() {
    let api = scripted();
    api.connections().script(|s| s.delay_turns = 1);
    // Two opens at once: the first answer may arrive after the second connection was opened.
    let html = settle(
        &api,
        vec![
            ConnectionsAction::Open(name("harbor-shop")),
            ConnectionsAction::Open(name("harbor-woo")),
        ],
        true,
    );
    assert!(
        html.contains("harborpine-store.example"),
        "the last one opened is shown: {html}"
    );
    assert_eq!(html.matches("aria-current=\"true\"").count(), 1, "{html}");
}

#[test]
fn thirty_connections_are_all_reachable() {
    let api = Rc::new(FakeAutomationApi::new());
    api.hub().script(|s| {
        s.connections = (0..30)
            .map(|i| {
                (
                    row(&format!("c{i:02}"), "http", true, None, None).row,
                    false,
                )
            })
            .collect();
    });
    let html = settle(&api, vec![], false);
    assert!(
        html.contains("c24") && !html.contains("c25"),
        "first page of 25: {html}"
    );
    assert!(html.contains("Show more connections"), "{html}");
    let html = settle(&api, vec![ConnectionsAction::MoreRows], false);
    assert!(
        html.contains("c29") && !html.contains("Show more connections"),
        "{html}"
    );
}

#[test]
fn a_hostile_fake_daemon_draws_only_text() {
    for index in 0..reyin_editor_core::screens::corpus::XSS_CORPUS.len() {
        let api = Rc::new(FakeAutomationApi::hostile(index));
        let html = settle(&api, vec![ConnectionsAction::Open(name("hostile"))], false);
        assert!(
            !html.contains("<script") && !html.contains("<img"),
            "#{index}: {html}"
        );
    }
}

#[test]
fn the_screen_asks_for_nothing_but_reads() {
    // Every action the screen can produce, on the fake: only the read calls are logged.
    let api = scripted();
    let _ = settle(
        &api,
        vec![
            ConnectionsAction::Open(name("rates-api")),
            ConnectionsAction::Close,
            ConnectionsAction::MoreRows,
            ConnectionsAction::Reload,
            ConnectionsAction::OpenFlows,
        ],
        false,
    );
    use reyin_editor_core::screens::automation::hub::HubCall;
    for call in api.hub().calls() {
        assert!(
            matches!(
                call,
                HubCall::ListConnections | HubCall::ConnectionQuarantined | HubCall::HooksStatus
            ),
            "{call:?}"
        );
    }
    assert!(
        api.connections()
            .calls()
            .iter()
            .all(|c| *c == ConnectionsCall::Detail)
    );
}

// ---- Check again re-reads the open connection ------------------------------------------------------

#[derive(Props, Clone)]
struct DriveThen {
    api: Rc<FakeAutomationApi>,
    /// What changes on the daemon between the first read and Check again.
    change: fn(&FakeAutomationApi),
}

impl PartialEq for DriveThen {
    fn eq(&self, other: &Self) -> bool {
        // The change is a plain function that never differs between renders of one test.
        Rc::ptr_eq(&self.api, &other.api)
    }
}

fn drive_then(p: DriveThen) -> Element {
    let sig = Sig::new();
    use_hook(move || {
        let api: Rc<dyn AutomationApi> = p.api.clone();
        let fake = p.api.clone();
        let change = p.change;
        spawn(async move {
            read_all(api.clone(), sig).await;
            handle(
                api.clone(),
                sig,
                ConnectionsAction::Open(name("harbor-shop")),
            )
            .await;
            change(&fake);
            handle(api.clone(), sig, ConnectionsAction::Reload).await;
        });
    });
    connections_element(sig, EventHandler::new(|_| {}))
}

fn settle_then(api: &Rc<FakeAutomationApi>, change: fn(&FakeAutomationApi)) -> String {
    let mut dom = VirtualDom::new_with_props(
        drive_then,
        DriveThen {
            api: api.clone(),
            change,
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

#[test]
fn check_again_reads_the_open_connection_again() {
    // The person opens harbor-shop (a secret is missing), sets the secret, restarts the service
    // and presses Check again: the row, the pane and the chip all say it is there now.
    let api = scripted();
    let html = settle_then(&api, |fake| {
        fake.hub().script(|s| {
            for (row, _) in &mut s.connections {
                row.secret_present = true;
            }
        });
        fake.connections().script(|s| {
            for d in &mut s.details {
                for c in &mut d.credentials {
                    c.secret_present = true;
                }
            }
        });
    });
    let pane = &html[html
        .find("id=\"conn-detail\"")
        .expect("the pane is open again")..];
    // Only the pane: the setup guide below it has the word "missing" in its closing line.
    let pane = &pane[..pane.find("class=\"conn-guide\"").expect("the guide")];
    assert!(pane.contains("signing</span> \u{2013} present"), "{pane}");
    assert!(!pane.contains("missing"), "{pane}");
    assert!(!pane.contains("Secret missing"), "{pane}");
    assert!(pane.contains("Ready"), "{pane}");
    assert!(!html.contains("Secret missing"), "{html}");
    // The detail was read twice: once when opened, once after the list was read again.
    assert_eq!(
        api.connections().calls(),
        [ConnectionsCall::Detail, ConnectionsCall::Detail]
    );

    // A connection that is gone from the settings file closes the pane.
    let html = settle_then(&scripted(), |fake| {
        fake.hub()
            .script(|s| s.connections.retain(|(r, _)| r.id != name("harbor-shop")));
    });
    assert!(
        !html.contains("conn-detail") && html.contains("harbor-woo"),
        "{html}"
    );
    // The service cannot be reached on Check again: the offline state, no stale pane.
    let html = settle_then(&scripted(), |fake| {
        fake.hub().script(|s| {
            s.failing = vec![(
                reyin_editor_core::screens::automation::hub::HubCallKind::ListConnections,
                ApiError::new(ApiErrorKind::Transport),
            )];
        });
    });
    assert!(
        html.contains("Check again") && !html.contains("conn-detail"),
        "{html}"
    );
}

// ---- a slow answer from before Check again -----------------------------------------------------------

/// A future that is pending once: one turn of the executor.
async fn one_turn() {
    #[derive(Default)]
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
    Once::default().await;
}

#[derive(Props, Clone)]
struct DriveStale {
    api: Rc<FakeAutomationApi>,
}

impl PartialEq for DriveStale {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.api, &other.api)
    }
}

/// Open a connection whose answer is slow (and taken from the daemon as it is now), then the
/// secret is set and Check again reads fresh; the slow answer arrives last.
fn drive_stale(p: DriveStale) -> Element {
    let sig = Sig::new();
    use_hook(move || {
        let api: Rc<dyn AutomationApi> = p.api.clone();
        let fake = p.api.clone();
        spawn(async move {
            read_all(api.clone(), sig).await;
            fake.connections().script(|s| s.delay_turns = 6);
            spawn(handle(
                api.clone(),
                sig,
                ConnectionsAction::Open(name("harbor-shop")),
            ));
            // Let the open go out and take its answer (the secret is still missing).
            one_turn().await;
            fake.hub().script(|s| {
                for (row, _) in &mut s.connections {
                    row.secret_present = true;
                }
            });
            fake.connections().script(|s| {
                s.delay_turns = 0;
                for d in &mut s.details {
                    for c in &mut d.credentials {
                        c.secret_present = true;
                    }
                }
            });
            handle(api.clone(), sig, ConnectionsAction::Reload).await;
        });
    });
    connections_element(sig, EventHandler::new(|_| {}))
}

#[test]
fn a_slow_answer_from_before_check_again_does_not_overwrite_the_fresh_one() {
    let api = scripted();
    let mut dom = VirtualDom::new_with_props(drive_stale, DriveStale { api: api.clone() });
    dom.rebuild_in_place();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        for _ in 0..60 {
            let _ = tokio::time::timeout(std::time::Duration::from_millis(5), dom.wait_for_work())
                .await;
            dom.render_immediate(&mut Mutations::default());
        }
    });
    let html = dioxus_ssr::render(&dom);
    let pane = &html[html.find("id=\"conn-detail\"").expect("the pane")..];
    let pane = &pane[..pane.find("class=\"conn-guide\"").expect("the guide")];
    // Both reads were made, the old one was slow, and the screen shows the fresh one.
    assert_eq!(
        api.connections().calls(),
        [ConnectionsCall::Detail, ConnectionsCall::Detail]
    );
    assert!(pane.contains("signing</span> \u{2013} present"), "{pane}");
    assert!(
        !pane.contains("missing") && pane.contains("Ready"),
        "{pane}"
    );
}

#[test]
fn secrets_that_the_service_does_not_report_are_not_called_none() {
    let mut d = detail("harbor-woo", &[], &[], Some(false));
    d.credentials_unreported = true;
    let mut case = Case::new(ConnectionsState::List, mixed());
    case.detail = open("harbor-woo", d);
    let html = render(case);
    assert!(
        html.contains("The service does not report which secrets this connection uses."),
        "{html}"
    );
    assert!(!html.contains("refers to no secret"), "{html}");
    // An empty list the service did report is "no secret".
    let mut case = Case::new(ConnectionsState::List, mixed());
    case.detail = open("harbor-woo", detail("harbor-woo", &[], &[], Some(false)));
    assert!(render(case).contains("refers to no secret"));
}
