//! Tests of the Inbound endpoints screen: every state it can reach has a golden HTML,
//! every text field of the service goes through the XSS corpus, nothing on the screen can change
//! anything, the address is never a link, the keyboard paths work, and the state-holding layer turns
//! actions into reads on the fake daemon. One golden per state (the DOM does not differ between the
//! light and dark themes); regenerate with `REYIN_BLESS=1`.

use super::{InboundView, OpenView, Sig, handle, inbound_element, read_all, refresh, refresh_loop};
use crate::corpus_harness::assert_corpus_inert;
use crate::inspector_tests::{element_id, install_test_converter, key_event};
use dioxus::dioxus_core::Mutations;
use dioxus::prelude::*;
use reyin_editor_core::screens::automation::hub::{
    ConnectionName, ConnectionRow, Credential, HooksConnection, HooksStatus, HubCall, Listener,
    ListenerState, NotRunningReason, PollerRole, PollerRow, PollerState, Rejected,
};
use reyin_editor_core::screens::automation::inbound::{
    DeliveryRow, DeliveryState, DropReason, LOG_MEMORY_CAP, RowParts,
};
use reyin_editor_core::screens::automation::inbound_model::{
    AddressLine, InboundAction, InboundModel, InboundState, LOG_CAPPED, LOG_NOTE, PollingCard,
    RowView, read_note,
};
use reyin_editor_core::screens::fakes::FakeAutomationApi;
use reyin_editor_core::screens::{
    ApiError, ApiErrorKind, AutomationApi, Cursor, Page, PageRequest, display_text,
};
use std::path::PathBuf;
use std::rc::Rc;

// ---- fixtures -----------------------------------------------------------------------------------

/// The screen's clock in every test: 2023-11-14 22:15 UTC.
const NOW: u64 = 1_700_000_100;

fn name(text: &str) -> ConnectionName {
    ConnectionName::new(text.to_owned())
}

fn crow(id: &str) -> ConnectionRow {
    ConnectionRow {
        id: name(id),
        name: display_text(id, 80),
        preset: display_text("shopify", 80),
        secret_present: true,
        flows: 1,
    }
}

fn listener(bind: &str) -> Listener {
    Listener {
        state: ListenerState::Listening,
        state_word: None,
        bind: Some(display_text(bind, 120)),
        tls: false,
        tls_not_after: None,
        allow_non_loopback: false,
    }
}

fn hc(id: &str) -> HooksConnection {
    HooksConnection {
        id: name(id),
        name: display_text(id, 80),
        last_verified_at: Some(1_700_000_000),
        accepted: 2,
        duplicate: 1,
        rejected: Rejected::default(),
        secret_ok: true,
        queue_depth: 0,
        queue_depth_capped: false,
        expiring_soon: 0,
        clock_skew_ms: None,
        polling: Vec::new(),
        credential: Some(Credential::Shared),
    }
}

fn status(l: Listener, conns: Vec<HooksConnection>) -> HooksStatus {
    let mut s = HooksStatus::listener_off();
    s.listener = l;
    s.connections = conns;
    s
}

fn poller(state: PollerState, reason: Option<NotRunningReason>, every: Option<u32>) -> PollerRow {
    PollerRow {
        topic: display_text("orders", 80),
        role: PollerRole::Reconcile,
        every_secs: every,
        state,
        reason,
        consecutive_failures: 0,
        last_error: None,
        last_success_at: None,
        truncated_runs: 0,
        throttled_runs: 0,
    }
}

fn drow(n: u64, state: &str) -> DeliveryRow {
    DeliveryRow::from_parts(&RowParts {
        delivery_id: &format!("dlv_{n:08}"),
        topic: "order_paid",
        received_at: 1_700_000_000 + n,
        state,
        body_bytes: 1_500 + n,
        body_sha256: "0123456789abcdef0123456789abcdef",
    })
}

fn page(rows: Vec<DeliveryRow>, next: Option<&str>) -> Page<DeliveryRow> {
    Page::new(
        rows,
        PageRequest::control(100),
        next.map(|n| Cursor::new(n.to_owned())),
        None,
    )
}

fn every_kind_of_row() -> Vec<DeliveryRow> {
    vec![
        drow(7, "pending"),
        drow(6, "handed_off"),
        drow(5, "done"),
        drow(4, "dropped_disabled"),
        drow(3, "dropped_operator"),
        drow(2, "dropped_something_new"),
        drow(1, "teleported"),
    ]
}

/// A model that has read `status` and `rows`, has `open` open, and has the first log page `log`
/// (`None`: the log is still loading).
fn build(
    status: Option<HooksStatus>,
    rows: Vec<ConnectionRow>,
    open: Option<&str>,
    log: Option<Result<Page<DeliveryRow>, ApiError>>,
) -> InboundModel {
    let mut m = InboundModel::new();
    m.begin_read(true);
    let g = m.list_generation();
    if let Some(s) = status {
        m.apply_status(g, Ok(s), NOW);
    }
    m.apply_page(g, &Page::new(rows, PageRequest::control(25), None, None));
    if let Some(id) = open {
        assert!(m.open(&name(id)));
        if let Some(result) = log {
            let g = m.generation();
            m.apply_log_first(&name(id), g, result);
        }
    }
    m
}

#[derive(Props, Clone, PartialEq)]
struct Case {
    state: InboundState,
    rows: Vec<RowView>,
    more: bool,
    open: Option<OpenView>,
}

fn case_of(m: &InboundModel) -> Case {
    Case {
        state: m.state(),
        rows: m.row_views(),
        more: m.next().is_some(),
        open: m.endpoint(NOW).map(|endpoint| OpenView {
            endpoint,
            log: m.log().cloned(),
            read_note: read_note(m.read_at()),
        }),
    }
}

fn view(case: Case) -> Element {
    rsx! {
        InboundView {
            state: case.state,
            rows: case.rows,
            more: case.more,
            open: case.open,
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

/// One connection, `harbor-shop`, open, on a listener at `bind` with `conn` as its counters.
fn open_shop(l: Listener, conn: HooksConnection, log: Result<Page<DeliveryRow>, ApiError>) -> Case {
    case_of(&build(
        Some(status(l, vec![conn])),
        vec![crow("harbor-shop")],
        Some("harbor-shop"),
        Some(log),
    ))
}

fn empty_log() -> Result<Page<DeliveryRow>, ApiError> {
    Ok(page(vec![], None))
}

fn lo() -> Listener {
    listener("127.0.0.1:8633")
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

const HOSTILE: &str = "<img src=x onerror=alert(1)> Order & \"quotes\" 'q'";

fn cases() -> Vec<(&'static str, Case)> {
    let two = vec![crow("harbor-shop"), crow("harbor-woo")];
    let mut waiting = hc("harbor-woo");
    waiting.queue_depth = 3;
    let list = case_of(&build(
        Some(status(lo(), vec![hc("harbor-shop"), waiting])),
        two.clone(),
        None,
        None,
    ));
    let mut rows_kept = build(Some(status(lo(), vec![])), two.clone(), None, None);
    rows_kept.fail(&ApiError::new(ApiErrorKind::Busy));
    let mut first_error = InboundModel::new();
    first_error.begin_read(true);
    first_error.fail(&ApiError::new(ApiErrorKind::Limit));
    let mut offline = build(Some(status(lo(), vec![])), two, None, None);
    offline.fail(&ApiError::new(ApiErrorKind::Transport));
    let mut empty = InboundModel::new();
    empty.begin_read(true);
    let g = empty.list_generation();
    empty.apply_page(g, &Page::new(vec![], PageRequest::control(25), None, None));

    let mut rejected = hc("harbor-shop");
    rejected.rejected = Rejected {
        auth: 28,
        rate_limited: 2,
        body_too_large: 1,
        ..Rejected::default()
    };
    // Noise from the internet: counted and listed, and no alert; the queue is at the daemon's cap.
    let mut noise = hc("harbor-shop");
    noise.rejected = Rejected {
        not_found: 50,
        method_not_allowed: 12,
        hygiene: 7,
        timeout: 4,
        unavailable: 3,
        other: 1,
        ..Rejected::default()
    };
    noise.queue_depth = 1_024;
    let mut clock = hc("harbor-shop");
    clock.rejected.auth = 3;
    clock.clock_skew_ms = Some(-180_000);
    let mut missing_secret = hc("harbor-shop");
    missing_secret.secret_ok = false;
    let mut checking = hc("harbor-shop");
    checking.polling = vec![
        {
            let mut p = poller(PollerState::Idle, None, Some(900));
            p.last_success_at = Some(1_700_000_000);
            p
        },
        {
            let mut p = poller(PollerState::Backoff, None, Some(300));
            p.consecutive_failures = 2;
            p.last_error = Some(display_text("Timeout", 80));
            p
        },
        poller(
            PollerState::NotRunning,
            Some(NotRunningReason::SecretMissing),
            None,
        ),
    ];
    let mut wide = listener("192.0.2.7:443");
    wide.tls = true;
    wide.tls_not_after = Some(NOW as i64 + 9 * 86_400 + 100);
    wide.allow_non_loopback = true;
    let mut expiring = hc("harbor-shop");
    expiring.expiring_soon = 2;
    let mut wide_status = status(wide, vec![expiring]);
    wide_status.expiring_window_secs = 900;
    wide_status.warnings = vec![display_text(
        "the TLS certificate of the listener expires in 9 days; renew it and restart reyind",
        240,
    )];
    let mut unknown = lo();
    unknown.state = ListenerState::Other;
    unknown.state_word = Some(display_text("exploding", 64));
    let mut hostile_conn = hc("hostile");
    hostile_conn.name = display_text(HOSTILE, 80);
    let mut hostile_row = crow("hostile");
    hostile_row.name = display_text(HOSTILE, 80);
    hostile_row.preset = display_text(HOSTILE, 80);
    let hostile_log = page(
        vec![
            DeliveryRow::from_parts(&RowParts {
                delivery_id: HOSTILE,
                topic: HOSTILE,
                received_at: 1_700_000_000,
                state: &format!("dropped_{HOSTILE}"),
                body_bytes: 12,
                body_sha256: HOSTILE,
            }),
            drow(1, HOSTILE),
        ],
        None,
    );
    let hostile = case_of(&build(
        Some(status(listener(HOSTILE), vec![hostile_conn])),
        vec![hostile_row],
        Some("hostile"),
        Some(Ok(hostile_log)),
    ));

    vec![
        ("list", list),
        ("loading", case_of(&InboundModel::new())),
        ("empty", case_of(&empty)),
        ("error-first-read", case_of(&first_error)),
        ("error-rows-kept", case_of(&rows_kept)),
        ("offline", case_of(&offline)),
        (
            "listener-off",
            case_of(&build(
                Some(HooksStatus::listener_off()),
                vec![crow("harbor-shop")],
                Some("harbor-shop"),
                Some(empty_log()),
            )),
        ),
        (
            "listener-off-log-readable",
            case_of(&build(
                Some(HooksStatus::listener_off()),
                vec![crow("harbor-shop")],
                Some("harbor-shop"),
                Some(Ok(page(every_kind_of_row(), None))),
            )),
        ),
        (
            "loopback-no-deliveries",
            open_shop(lo(), hc("harbor-shop"), empty_log()),
        ),
        (
            "loopback-log",
            open_shop(
                lo(),
                hc("harbor-shop"),
                Ok(page(every_kind_of_row(), Some("c7"))),
            ),
        ),
        (
            "rejection-alert",
            open_shop(lo(), rejected, Ok(page(every_kind_of_row(), None))),
        ),
        ("clock-warning", open_shop(lo(), clock, empty_log())),
        ("scanner-noise", open_shop(lo(), noise, empty_log())),
        (
            "secret-missing",
            open_shop(lo(), missing_secret, empty_log()),
        ),
        ("backup-check", open_shop(lo(), checking, empty_log())),
        (
            "network-listener",
            case_of(&build(
                Some(wide_status),
                vec![crow("harbor-shop")],
                Some("harbor-shop"),
                Some(empty_log()),
            )),
        ),
        (
            "state-not-reported",
            open_shop(unknown, hc("harbor-shop"), empty_log()),
        ),
        (
            "log-loading",
            case_of(&build(
                Some(status(lo(), vec![hc("harbor-shop")])),
                vec![crow("harbor-shop")],
                Some("harbor-shop"),
                None,
            )),
        ),
        (
            "log-error",
            open_shop(
                lo(),
                hc("harbor-shop"),
                Err(ApiError::new(ApiErrorKind::Busy)),
            ),
        ),
        ("hostile-names", hostile),
    ]
}

#[test]
fn golden_inbound_states() {
    for (label, case) in cases() {
        golden(&format!("inbound-{label}"), &render(case));
    }
    // A golden shows the hostile text escaped, never as markup.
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

/// Item 22a: once the daemon's pending scan hit its cap it marks every connection capped, and each
/// row says "N or more" (a row counted at zero too); below the cap the count is exact.
#[test]
fn a_capped_pending_count_reads_or_more_per_connection() {
    let two = vec![crow("harbor-shop"), crow("harbor-woo")];
    let draw = |capped: bool| {
        let mut shop = hc("harbor-shop");
        shop.queue_depth = 1_000;
        shop.queue_depth_capped = capped;
        let mut woo = hc("harbor-woo");
        woo.queue_depth = 0;
        woo.queue_depth_capped = capped;
        render(case_of(&build(
            Some(status(lo(), vec![shop, woo])),
            two.clone(),
            None,
            None,
        )))
    };
    let html = draw(true);
    assert!(
        html.contains("1,000 or more waiting to be handed to a flow"),
        "{html}"
    );
    assert!(
        html.contains("Waiting to be handed to a flow: not counted"),
        "{html}"
    );
    // Only the counted row says "or more"; the zero row does not.
    assert_eq!(html.matches("or more waiting").count(), 1, "{html}");
    let html = draw(false);
    assert!(
        html.contains("1000 waiting to be handed to a flow"),
        "{html}"
    );
    assert!(!html.contains("or more"), "{html}");
}

#[test]
fn every_state_draws_its_reason_and_the_right_actions() {
    let buttons = |html: &str| html.matches("<button").count();
    let by_label = |label: &str| {
        cases()
            .into_iter()
            .find(|(l, _)| *l == label)
            .map(|(_, c)| render(c))
            .expect("a case")
    };
    // Loading: the reason, no list, no guidance, no button.
    let html = by_label("loading");
    assert!(html.contains("Reading the inbound endpoints"), "{html}");
    assert!(
        !html.contains("inb-items") && !html.contains("How a shop reaches"),
        "{html}"
    );
    assert_eq!(buttons(&html), 0);
    // No connections: the reason and Check again.
    let html = by_label("empty");
    assert!(html.contains("No connections are set up yet"), "{html}");
    assert_eq!(buttons(&html), 1);
    assert!(html.contains(">Check again</button>"), "{html}");
    // Error: the fixed sentence of its kind, Try again, and the rows stay.
    let html = by_label("error-rows-kept");
    assert!(html.contains(ApiErrorKind::Busy.sentence()), "{html}");
    assert!(
        html.contains(">Try again</button>") && html.contains("harbor-woo"),
        "{html}"
    );
    let html = by_label("error-first-read");
    assert!(html.contains(ApiErrorKind::Limit.sentence()), "{html}");
    // Offline: the list is hidden; the reason and Check again.
    let html = by_label("offline");
    assert!(
        html.contains("could not reach its background service"),
        "{html}"
    );
    assert!(
        !html.contains("harbor-woo") && !html.contains("inb-items"),
        "{html}"
    );
    assert_eq!(buttons(&html), 1);
    // The list: a row each, the listener chip, what waits, and the guidance.
    let html = by_label("list");
    assert_eq!(html.matches("class=\"conn-row\"").count(), 2, "{html}");
    assert!(html.contains("Listening, this computer only"), "{html}");
    assert!(html.contains("3 waiting to be handed to a flow"), "{html}");
    assert!(html.contains("How a shop reaches this computer"), "{html}");
    assert!(!html.contains("inb-detail"), "nothing is open: {html}");
    // The log's own states.
    let html = by_label("log-loading");
    assert!(html.contains("Reading the delivery log"), "{html}");
    let html = by_label("log-error");
    assert!(html.contains(ApiErrorKind::Busy.sentence()), "{html}");
    assert!(html.contains(">Try again</button>"), "{html}");
    let html = by_label("loopback-no-deliveries");
    assert!(html.contains("Nothing has arrived yet"), "{html}");
    assert!(
        html.contains("&#34;How a shop reaches this computer&#34;")
            || html.contains("How a shop reaches this computer"),
        "{html}"
    );
}

#[test]
fn the_listener_states_say_what_is_true() {
    let by_label = |label: &str| {
        cases()
            .into_iter()
            .find(|(l, _)| *l == label)
            .map(|(_, c)| render(c))
            .expect("a case")
    };
    // Off: one state for "switched off" and "could not start", with no action that picks a port.
    let html = by_label("listener-off");
    assert!(html.contains("Not listening"), "{html}");
    assert!(
        html.contains("The service reports that no listener is running"),
        "{html}"
    );
    for claim in ["could not start", "another program", "another port"] {
        assert!(!html.contains(claim), "no cause is named: {claim}");
    }
    assert!(
        html.contains("There is no address while the listener is not running."),
        "{html}"
    );
    assert!(
        html.contains("only while the listener is running"),
        "backup check: {html}"
    );
    assert!(!html.contains("port 8633"), "no claim about a port: {html}");
    // Loopback: the address, and that a shop reaches it only through a tunnel you run.
    let html = by_label("loopback-no-deliveries");
    assert!(
        html.contains("http://127.0.0.1:8633/hooks/harbor-shop"),
        "{html}"
    );
    assert!(html.contains("works only on this computer"), "{html}");
    assert!(
        html.contains("only through a tunnel that you run yourself"),
        "{html}"
    );
    // Not understood: not reported, no address, the word only in Details.
    let html = by_label("state-not-reported");
    assert!(
        html.contains("Not reported") && html.contains("The service reported the state: exploding"),
        "{html}"
    );
    assert!(html.contains("<summary>Details</summary>"), "{html}");
    // The network listener: the wider-listener note, the certificate, https, the service's warning.
    let html = by_label("network-listener");
    assert!(html.contains("Listening on the network"), "{html}");
    assert!(
        html.contains("https://192.0.2.7:443/hooks/harbor-shop"),
        "{html}"
    );
    assert!(html.contains("The certificate ends in 9 days."), "{html}");
    assert!(
        html.contains("accept connections from other computers"),
        "{html}"
    );
    assert!(
        html.contains("2 recorded messages will be dropped within about 15 minutes"),
        "{html}"
    );
    assert!(html.contains("The service reports:"), "{html}");
    assert!(
        html.contains("This listener accepts connections from the network"),
        "{html}"
    );
}

#[test]
fn the_notices_and_counters_come_from_the_facts() {
    let by_label = |label: &str| {
        cases()
            .into_iter()
            .find(|(l, _)| *l == label)
            .map(|(_, c)| render(c))
            .expect("a case")
    };
    let html = by_label("rejection-alert");
    assert!(
        html.contains("Many messages failed the signature check: 28 since the service started"),
        "{html}"
    );
    assert!(
        html.contains("Signature or time stamp not accepted: 28"),
        "{html}"
    );
    assert!(html.contains(">Go to Connections</button>"), "{html}");
    // The counters say what they count and no window.
    assert!(
        html.contains("Counted by the service since it started"),
        "{html}"
    );
    let lower = html.to_ascii_lowercase();
    for word in ["today", "last hour", "in the last"] {
        assert!(!lower.contains(word), "{word}: {html}");
    }
    assert!(
        html.contains("Read from the service at 2023-11-14 22:15 UTC."),
        "{html}"
    );
    let html = by_label("clock-warning");
    assert!(
        html.contains("This computer&#39;s clock may be wrong")
            || html.contains("clock may be wrong"),
        "{html}"
    );
    assert!(html.contains("about 3 minutes"), "{html}");
    assert!(html.contains("more than 5 minutes off"), "{html}");
    // Noise raises no alert, is listed by its own reasons, and the queue says where it stops.
    let html = by_label("scanner-noise");
    assert!(
        !html.contains("Many messages") && !html.contains("clock may be wrong"),
        "{html}"
    );
    for want in [
        "Address not found: 50",
        "Wrong method: 12",
        "Refused (browser request or host name): 7",
        "Too slow: 4",
        "Service could not take it: 3",
        "Other reason: 1",
        "Waiting to be handed to a flow",
        "1,024 or more",
    ] {
        assert!(html.contains(want), "{want}: {html}");
    }
    assert!(!html.contains("Recorded, not printed yet"), "{html}");
    let html = by_label("secret-missing");
    assert!(
        html.contains("cannot find the secret of this connection"),
        "{html}"
    );
    assert!(html.contains("The service cannot find it."), "{html}");
    let html = by_label("loopback-no-deliveries");
    assert!(
        !html.contains("Many messages") && !html.contains("clock may be wrong"),
        "{html}"
    );
    assert!(
        html.contains("Found by the service. Reyin never shows it."),
        "{html}"
    );
    // The backup check, on and off, and a poller that is not running.
    let html = by_label("backup-check");
    assert!(html.contains("chip chip-on\">On"), "{html}");
    assert!(html.contains("Checks every 15 minutes."), "{html}");
    assert!(html.contains("Checks every 5 minutes."), "{html}");
    assert!(
        html.contains("Last problem: <span class=\"screen-text\">Timeout"),
        "{html}"
    );
    assert!(
        html.contains("Not running: the secret for asking the shop is missing."),
        "{html}"
    );
    let html = by_label("loopback-no-deliveries");
    assert!(
        html.contains("No backup check is set up for this connection."),
        "{html}"
    );
    assert!(!html.contains("chip-on\">On"), "{html}");
}

#[test]
fn the_log_shows_every_state_with_a_sentence_and_no_content() {
    let html = cases()
        .into_iter()
        .find(|(l, _)| *l == "loopback-log")
        .map(|(_, c)| render(c))
        .expect("the case");
    for want in [
        "Waiting",
        "Handed to a flow",
        "Done",
        "Not run",
        "Not reported",
        "Recorded. Waiting to be handed to a flow.",
        "Handed to a flow, which started a run.",
        "Not run: every flow for this event is switched off.",
        "Dropped by hand. It will not print.",
        "Not run, for a reason this version of Reyin does not know.",
        "Reyin does not know this state",
        "fingerprint",
        "01234567",
        "1.4 KiB",
        "2023-11-14 22:13 UTC",
    ] {
        assert!(html.contains(want), "{want}: {html}");
    }
    // The unknown reason and state are in Details, never in a sentence.
    assert!(html.contains("<summary>Details</summary>"), "{html}");
    assert!(
        html.contains("something_new") && html.contains("teleported"),
        "{html}"
    );
    assert!(html.contains(LOG_NOTE), "{html}");
    // There is more: Load more, and not the memory-cap sentence.
    assert!(html.contains(">Load more</button>"), "{html}");
    assert!(!html.contains(LOG_CAPPED), "{html}");
    // A log that was readable with the listener off.
    let off = cases()
        .into_iter()
        .find(|(l, _)| *l == "listener-off-log-readable")
        .map(|(_, c)| render(c))
        .expect("the case");
    assert!(
        off.contains("Not listening") && off.contains("dlv_00000007"),
        "{off}"
    );
}

#[test]
fn the_address_is_text_never_a_link() {
    for (label, case) in cases() {
        let html = render(case);
        // No anchor, no URL attribute at all on this screen.
        // As attributes (a space, the name and a quote): hostile text may mention the words.
        for banned in [
            "<a ",
            " href=\"",
            " src=\"",
            " srcset=\"",
            " action=\"",
            " style=\"",
        ] {
            assert!(!html.contains(banned), "{label}: {banned}");
        }
    }
    let html = render(open_shop(lo(), hc("harbor-shop"), empty_log()));
    assert!(
        html.contains("<code class=\"inb-address\">http://127.0.0.1:8633/hooks/harbor-shop</code>"),
        "{html}"
    );
}

#[test]
fn no_write_control_is_drawn() {
    // Across every golden state: the only buttons read or move on the screen.
    let allowed = [
        "Try again",
        "Check again",
        "Show more connections",
        "Close details",
        "Go to Connections",
        "Load more",
    ];
    let mut seen = std::collections::HashSet::new();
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
            seen.insert(text.to_owned());
        }
        for control in [
            "<input",
            "<textarea",
            "<select",
            "<form",
            "type=\"password\"",
        ] {
            assert!(!html.contains(control), "{label}: {control}");
        }
        // Nothing the mockup draws that this version cannot do.
        for phrase in [
            "Copy address",
            "Delete them now",
            "Make a new secret",
            "Replace the secret",
            "Open date and time settings",
            "Check now",
            "Poll now",
            "Turn on automation",
        ] {
            assert!(!html.contains(phrase), "{label}: {phrase}");
        }
    }
    assert!(seen.contains("Load more") && seen.contains("Go to Connections"));
}

#[test]
fn the_memory_cap_is_said_on_the_screen() {
    let mut m = build(
        Some(status(lo(), vec![hc("harbor-shop")])),
        vec![crow("harbor-shop")],
        Some("harbor-shop"),
        None,
    );
    let g = m.generation();
    let id = name("harbor-shop");
    let rows = |from: u64, n: u64| -> Vec<DeliveryRow> {
        (0..n).map(|i| drow(from - i, "done")).collect()
    };
    m.apply_log_first(&id, g, Ok(page(rows(5_000, 100), Some("c1"))));
    let mut top = 4_900;
    let mut cursor = 1;
    while let Some(requested) = m.log().and_then(|l| l.next().cloned()) {
        let next = format!("c{}", cursor + 1);
        m.apply_log_more(&id, g, &requested, Ok(page(rows(top, 100), Some(&next))));
        top -= 100;
        cursor += 1;
    }
    assert_eq!(m.log().expect("log").rows().len(), LOG_MEMORY_CAP);
    let html = render(case_of(&m));
    assert!(html.contains(LOG_CAPPED), "{html}");
    assert!(!html.contains(">Load more</button>"), "{html}");
    assert_eq!(html.matches("<tr").count(), LOG_MEMORY_CAP + 1);
}

// ---- hostile text -------------------------------------------------------------------------------

/// A case with every conditional part of the page drawn: a state word, a wide listener, the
/// service's warnings, a poller with a last error, and a log with an unknown reason and state.
fn full_case(change: impl FnOnce(&mut Case)) -> Case {
    let mut conn = hc("harbor-shop");
    conn.polling = vec![{
        let mut p = poller(PollerState::Backoff, None, Some(900));
        p.last_error = Some(display_text("Timeout", 80));
        p
    }];
    conn.rejected.auth = 20;
    let mut l = listener("192.0.2.7:443");
    l.state_word = Some(display_text("x", 64));
    let mut s = status(l, vec![conn]);
    s.warnings = vec![display_text("a warning", 240)];
    let mut case = case_of(&build(
        Some(s),
        vec![crow("harbor-shop")],
        Some("harbor-shop"),
        Some(Ok(page(every_kind_of_row(), None))),
    ));
    change(&mut case);
    case
}

fn with_endpoint(
    change: impl FnOnce(&mut reyin_editor_core::screens::automation::inbound_model::EndpointView),
) -> Case {
    full_case(|c| change(&mut c.open.as_mut().expect("open").endpoint))
}

/// A case whose open log is `rows`.
fn with_rows(rows: Vec<DeliveryRow>) -> Case {
    case_of(&build(
        Some(status(lo(), vec![hc("harbor-shop")])),
        vec![crow("harbor-shop")],
        Some("harbor-shop"),
        Some(Ok(page(rows, None))),
    ))
}

#[test]
fn inbound_texts_are_inert_for_the_corpus() {
    assert_corpus_inert("EndpointView.name", |t| {
        mount(with_endpoint(|e| e.name = t))
    });
    assert_corpus_inert("EndpointView.kind", |t| {
        mount(with_endpoint(|e| e.kind = t))
    });
    assert_corpus_inert("EndpointView.state_word (details)", |t| {
        mount(with_endpoint(|e| e.state_word = Some(t)))
    });
    assert_corpus_inert("Listener.state_word", |t| {
        mount(with_endpoint(|e| e.state_word = Some(t)))
    });
    assert_corpus_inert("AddressLine.Url", |t| {
        mount(with_endpoint(|e| e.address = AddressLine::Url(t)))
    });
    assert_corpus_inert("AddressLine.BindOnly", |t| {
        mount(with_endpoint(|e| e.address = AddressLine::BindOnly(t)))
    });
    assert_corpus_inert("EndpointView.listens_on", |t| {
        mount(with_endpoint(|e| e.listens_on = Some(t)))
    });
    assert_corpus_inert("Listener.bind (inbound screen)", |t| {
        mount(with_endpoint(|e| e.listens_on = Some(t)))
    });
    assert_corpus_inert("EndpointView.service_warnings", |t| {
        mount(with_endpoint(|e| e.service_warnings = vec![t]))
    });
    assert_corpus_inert("HooksStatus.warnings (inbound screen)", |t| {
        mount(with_endpoint(|e| e.service_warnings = vec![t]))
    });
    // A check's topic (`which` 0) and its last error (`which` 1).
    let check = |t: reyin_editor_core::screens::DisplayText, which: u8| {
        mount(with_endpoint(|e| {
            if let PollingCard::Checks(lines) = &mut e.polling {
                if which == 0 {
                    lines[0].topic = t;
                } else {
                    lines[0].last_error = Some(t);
                }
            }
        }))
    };
    assert_corpus_inert("CheckLine.topic", |t| check(t, 0));
    assert_corpus_inert("PollerRow.topic (inbound screen)", |t| check(t, 0));
    assert_corpus_inert("CheckLine.last_error", |t| check(t, 1));
    assert_corpus_inert("PollerRow.last_error (inbound screen)", |t| check(t, 1));
    // The list's own texts, drawn by this screen.
    assert_corpus_inert("RowView.name", |t| mount(full_case(|c| c.rows[0].name = t)));
    assert_corpus_inert("RowView.kind", |t| mount(full_case(|c| c.rows[0].kind = t)));
    assert_corpus_inert("HooksConnection.name (inbound screen)", |t| {
        mount(full_case(|c| c.rows[0].name = t))
    });
    // The log.
    assert_corpus_inert("DeliveryRow.id", |t| {
        let mut row = drow(1, "done");
        row.id = t;
        mount(with_rows(vec![row]))
    });
    assert_corpus_inert("DeliveryRow.topic", |t| {
        let mut row = drow(1, "done");
        row.topic = t;
        mount(with_rows(vec![row]))
    });
    assert_corpus_inert("DeliveryRow.hash_short", |t| {
        let mut row = drow(1, "done");
        row.hash_short = t;
        mount(with_rows(vec![row]))
    });
    assert_corpus_inert("DeliveryState.Other", |t| {
        let mut row = drow(1, "done");
        row.state = DeliveryState::Other(t);
        mount(with_rows(vec![row]))
    });
    assert_corpus_inert("DropReason.Other", |t| {
        let mut row = drow(1, "done");
        row.state = DeliveryState::Dropped(DropReason::Other(t));
        mount(with_rows(vec![row]))
    });
}

// ---- the keyboard -------------------------------------------------------------------------------

#[derive(Props, Clone, PartialEq)]
struct Probe {
    open: bool,
}

fn probe_rows() -> Vec<RowView> {
    case_of(&build(
        Some(status(lo(), vec![])),
        vec![crow("harbor-shop"), crow("harbor-woo"), crow("rates-api")],
        None,
        None,
    ))
    .rows
}

/// The screen with a log of the actions it sent, written into the page.
fn probe(p: Probe) -> Element {
    let mut log = use_signal(Vec::<InboundAction>::new);
    let text = format!("{:?}", log());
    let open = p.open.then(|| {
        full_case(|c| c.rows = probe_rows())
            .open
            .expect("an open connection")
    });
    rsx! {
        InboundView {
            state: InboundState::List,
            rows: probe_rows(),
            more: true,
            open,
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
    let first = element_id(&edits, "inb-row-0");
    let second = element_id(&edits, "inb-row-1");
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
    let two = element_id(&edits, "inb-two");
    dom.runtime()
        .handle_event("keydown", key_event(Key::Enter), two);
    assert_eq!(logged(&mut dom), "[]", "Enter in the screen does nothing");
    dom.runtime()
        .handle_event("keydown", key_event(Key::Escape), two);
    assert_eq!(logged(&mut dom), "[Close]");
    // With nothing open, Escape does nothing.
    let (mut dom, edits) = probe_dom(false);
    let two = element_id(&edits, "inb-two");
    dom.runtime()
        .handle_event("keydown", key_event(Key::Escape), two);
    assert_eq!(logged(&mut dom), "[]");
}

#[test]
fn tab_order_is_the_page_order_of_native_buttons() {
    let html = render(full_case(|c| {
        c.rows = probe_rows();
        c.more = true;
        // The secret is missing and a log has more to load: every button of the page is drawn.
        let open = c.open.as_mut().expect("open");
        open.endpoint.check =
            reyin_editor_core::screens::automation::inbound_model::SignatureCheck::NotFound;
    }));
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
            "Open inbound endpoint harbor-shop (row 1)",
            "Open inbound endpoint harbor-woo (row 2)",
            "Open inbound endpoint rates-api (row 3)",
            "Show more connections",
            "Close details",
            "Go to Connections",
        ],
        "{html}"
    );
    for button in html.split("<button").skip(1) {
        let tag = button.split('>').next().unwrap_or("");
        assert!(tag.contains("type=\"button\""), "{tag}");
    }
    // A log with more to load puts Load more last on the page, after the table.
    let log_more = render(
        cases()
            .into_iter()
            .find(|(l, _)| *l == "loopback-log")
            .expect("case")
            .1,
    );
    let at_table = log_more.find("<table").expect("table");
    let at_more = log_more.find(">Load more</button>").expect("load more");
    assert!(at_more > at_table);
    // The open row says so, and only that row.
    assert_eq!(html.matches("aria-current=\"true\"").count(), 1, "{html}");
}

// ---- the state-holding layer, against the fake daemon ---------------------------------------------

#[derive(Props, Clone)]
struct Drive {
    api: Rc<FakeAutomationApi>,
    actions: Vec<InboundAction>,
    /// Start every action at once (each its own task) instead of one after the other.
    concurrent: bool,
    /// Run one periodic read after the actions.
    then_refresh: bool,
}

impl PartialEq for Drive {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.api, &other.api)
            && self.actions == other.actions
            && self.concurrent == other.concurrent
            && self.then_refresh == other.then_refresh
    }
}

fn drive(p: Drive) -> Element {
    let sig = Sig::with_clock(|| NOW);
    use_hook(move || {
        let api: Rc<dyn AutomationApi> = p.api.clone();
        let actions = p.actions.clone();
        let (concurrent, then_refresh) = (p.concurrent, p.then_refresh);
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
            if then_refresh {
                refresh(&api, sig).await;
            }
        });
    });
    inbound_element(sig, EventHandler::new(|_| {}))
}

fn settle_with(
    api: &Rc<FakeAutomationApi>,
    actions: Vec<InboundAction>,
    concurrent: bool,
    then_refresh: bool,
) -> String {
    let mut dom = VirtualDom::new_with_props(
        drive,
        Drive {
            api: api.clone(),
            actions,
            concurrent,
            then_refresh,
        },
    );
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
    dioxus_ssr::render(&dom)
}

fn settle(api: &Rc<FakeAutomationApi>, actions: Vec<InboundAction>) -> String {
    settle_with(api, actions, false, false)
}

/// Two connections; the first has a log of 30 rows, the second a short one.
fn scripted() -> Rc<FakeAutomationApi> {
    let api = Rc::new(FakeAutomationApi::new());
    api.hub().script(|s| {
        s.connections = vec![(crow("harbor-shop"), false), (crow("harbor-woo"), false)];
        let mut conn = hc("harbor-shop");
        conn.accepted = 30;
        s.hooks = Ok(status(lo(), vec![conn, hc("harbor-woo")]));
    });
    api.inbound().script(|s| {
        s.logs = vec![
            (
                name("harbor-shop"),
                (0..30).rev().map(|n| drow(n + 100, "done")).collect(),
            ),
            (name("harbor-woo"), vec![drow(1, "pending")]),
        ];
    });
    api
}

#[test]
fn the_screen_reads_the_status_the_list_and_one_log() {
    let api = scripted();
    let html = settle(&api, vec![]);
    for want in ["harbor-shop", "harbor-woo", "Listening, this computer only"] {
        assert!(html.contains(want), "{want}: {html}");
    }
    assert!(
        !html.contains("inb-detail"),
        "two connections: nothing opens by itself: {html}"
    );
    assert!(api.inbound().calls().is_empty());
    // Opening reads that one connection's first page of 25 and shows it with Load more.
    let html = settle(&api, vec![InboundAction::Open(name("harbor-shop"))]);
    assert!(html.contains("Shop events: harbor-shop"), "{html}");
    assert!(
        html.contains("dlv_00000129") && !html.contains("dlv_00000104"),
        "25 rows: {html}"
    );
    assert!(html.contains(">Load more</button>"), "{html}");
    assert_eq!(html.matches("<tr").count(), 26);
    let calls = api.inbound().calls();
    assert_eq!(calls.len(), 1);
    assert_eq!((calls[0].limit, calls[0].after.clone()), (25, None));
    // Load more reads the next page from the cursor, and the button goes when there is no more.
    let html = settle(
        &api,
        vec![
            InboundAction::Open(name("harbor-shop")),
            InboundAction::MoreLog,
        ],
    );
    assert_eq!(html.matches("<tr").count(), 31, "{html}");
    assert!(
        html.contains("dlv_00000100") && !html.contains(">Load more</button>"),
        "{html}"
    );
    // Close hides it; a name that is not in the list opens nothing and reads nothing.
    let html = settle(
        &api,
        vec![
            InboundAction::Open(name("harbor-shop")),
            InboundAction::Close,
        ],
    );
    assert!(!html.contains("inb-detail"), "{html}");
    let before = api.inbound().calls().len();
    let _ = settle(&api, vec![InboundAction::Open(name("zzz"))]);
    assert_eq!(api.inbound().calls().len(), before);
}

#[test]
fn the_only_connection_opens_by_itself_once() {
    let api = scripted();
    api.hub()
        .script(|s| s.connections = vec![(crow("harbor-shop"), false)]);
    let html = settle(&api, vec![]);
    assert!(html.contains("Shop events: harbor-shop"), "{html}");
    assert_eq!(api.inbound().calls().len(), 1);
    // Closed by the person: it stays closed.
    let api = scripted();
    api.hub()
        .script(|s| s.connections = vec![(crow("harbor-shop"), false)]);
    let html = settle(&api, vec![InboundAction::Close]);
    assert!(!html.contains("inb-detail"), "{html}");
}

#[test]
fn errors_are_fixed_sentences_and_try_again_reads_again() {
    use reyin_editor_core::screens::automation::hub::HubCallKind;
    // The list fails with a refusal: the sentence and Try again.
    let api = scripted();
    api.hub().script(|s| {
        s.failing = vec![(
            HubCallKind::ListConnections,
            ApiError::new(ApiErrorKind::Refused),
        )];
    });
    let html = settle(&api, vec![]);
    assert!(
        html.contains(ApiErrorKind::Refused.sentence()) && html.contains("Try again"),
        "{html}"
    );
    // The status cannot be reached: the offline state, and nothing else is asked.
    let api = scripted();
    api.hub().script(|s| {
        s.failing = vec![(
            HubCallKind::HooksStatus,
            ApiError::new(ApiErrorKind::Transport),
        )];
    });
    let html = settle(&api, vec![]);
    assert!(
        html.contains("Check again") && !html.contains("inb-items"),
        "{html}"
    );
    assert!(
        !api.hub().calls().contains(&HubCall::ListConnections),
        "stopped after the status"
    );
    // It comes back: Check again reads everything.
    api.hub().script(|s| s.failing.clear());
    let html = settle(&api, vec![InboundAction::Reload]);
    assert!(html.contains("harbor-woo"), "{html}");
    // A log that fails shows the fixed sentence and Try again; Try again reads it.
    let api = scripted();
    api.inbound()
        .script(|s| s.failing = Some(ApiError::new(ApiErrorKind::Busy)));
    let html = settle(&api, vec![InboundAction::Open(name("harbor-shop"))]);
    assert!(
        html.contains(ApiErrorKind::Busy.sentence()) && html.contains("Try again"),
        "{html}"
    );
    api.inbound().script(|s| s.failing = None);
    let html = settle(
        &api,
        vec![
            InboundAction::Open(name("harbor-shop")),
            InboundAction::ReloadLog,
        ],
    );
    assert!(html.contains("dlv_00000129"), "{html}");
    // No connection at all: the reason.
    let html = settle(&Rc::new(FakeAutomationApi::new()), vec![]);
    assert!(html.contains("No connections are set up yet"), "{html}");
    // The status says no listener (an answer, not an error): the page says so, and the log reads.
    let api = scripted();
    api.hub()
        .script(|s| s.hooks = Ok(HooksStatus::listener_off()));
    let html = settle(&api, vec![InboundAction::Open(name("harbor-shop"))]);
    assert!(
        html.contains("Not listening") && html.contains("dlv_00000129"),
        "{html}"
    );
}

#[test]
fn a_slow_log_answer_for_another_connection_is_dropped() {
    let api = scripted();
    api.inbound().script(|s| s.delay_turns = 1);
    // Two opens at once: the first answer may arrive after the second connection was opened.
    let html = settle_with(
        &api,
        vec![
            InboundAction::Open(name("harbor-shop")),
            InboundAction::Open(name("harbor-woo")),
        ],
        true,
        false,
    );
    assert!(html.contains("Shop events: harbor-woo"), "{html}");
    assert!(
        html.contains("dlv_00000001") && !html.contains("dlv_00000129"),
        "{html}"
    );
    assert_eq!(html.matches("aria-current=\"true\"").count(), 1, "{html}");
}

#[test]
fn a_periodic_read_updates_the_counters_and_the_log_and_changes_nothing() {
    let api = scripted();
    // After the first read the daemon counts more and a new delivery arrives.
    let html = {
        let fake = api.clone();
        let mut dom = VirtualDom::new_with_props(
            drive_then_change,
            ThenChange {
                api: api.clone(),
                change: Rc::new(move || {
                    fake.hub().script(|s| {
                        let mut conn = hc("harbor-shop");
                        conn.accepted = 31;
                        s.hooks = Ok(status(lo(), vec![conn, hc("harbor-woo")]));
                    });
                    fake.inbound().script(|s| {
                        let rows = &mut s.logs[0].1;
                        rows.insert(0, drow(500, "pending"));
                    });
                }),
            },
        );
        dom.rebuild_in_place();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        runtime.block_on(async {
            for _ in 0..60 {
                let _ =
                    tokio::time::timeout(std::time::Duration::from_millis(5), dom.wait_for_work())
                        .await;
                dom.render_immediate(&mut Mutations::default());
            }
        });
        dioxus_ssr::render(&dom)
    };
    assert!(html.contains("<dd>31</dd>"), "the counter moved: {html}");
    assert!(
        html.contains("dlv_00000500"),
        "the new row is on top: {html}"
    );
    // Every call it made is a read.
    for call in api.hub().calls() {
        assert!(
            matches!(call, HubCall::ListConnections | HubCall::HooksStatus),
            "{call:?}"
        );
    }
}

#[derive(Props, Clone)]
struct ThenChange {
    api: Rc<FakeAutomationApi>,
    change: Rc<dyn Fn()>,
}

impl PartialEq for ThenChange {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.api, &other.api)
    }
}

fn drive_then_change(p: ThenChange) -> Element {
    let sig = Sig::with_clock(|| NOW);
    use_hook(move || {
        let api: Rc<dyn AutomationApi> = p.api.clone();
        let change = p.change.clone();
        spawn(async move {
            read_all(api.clone(), sig).await;
            handle(api.clone(), sig, InboundAction::Open(name("harbor-shop"))).await;
            change();
            refresh(&api, sig).await;
        });
    });
    inbound_element(sig, EventHandler::new(|_| {}))
}

#[test]
fn a_hostile_fake_daemon_draws_only_text() {
    for index in 0..reyin_editor_core::screens::corpus::XSS_CORPUS.len() {
        let api = Rc::new(FakeAutomationApi::hostile(index));
        let html = settle(&api, vec![InboundAction::Open(name("hostile"))]);
        assert!(
            !html.contains("<script") && !html.contains("<img") && !html.contains("<svg"),
            "#{index}: {html}"
        );
        assert!(html.contains("inb-detail"), "#{index}: the page opened");
    }
}

#[test]
fn the_screen_asks_for_nothing_but_reads() {
    // Every action the screen can produce, on the fake: only the read calls are logged.
    let api = scripted();
    let _ = settle_with(
        &api,
        vec![
            InboundAction::Open(name("harbor-shop")),
            InboundAction::MoreLog,
            InboundAction::ReloadLog,
            InboundAction::Close,
            InboundAction::Open(name("harbor-woo")),
            InboundAction::MoreConnections,
            InboundAction::Reload,
            InboundAction::OpenConnections,
        ],
        false,
        true,
    );
    for call in api.hub().calls() {
        assert!(
            matches!(call, HubCall::ListConnections | HubCall::HooksStatus),
            "{call:?}"
        );
    }
    assert!(!api.inbound().calls().is_empty());
    // The other areas of the fake were not called at all.
    assert!(api.connections().calls().is_empty());
    assert!(api.builder().calls().is_empty());
}

#[test]
fn guidance_takes_no_service_text() {
    // The guidance and the setup steps are the same whatever the service says: only the lead-in
    // changes with the kind of listener.
    let a = render(full_case(|_| {}));
    let b = render(with_endpoint(|e| {
        e.name = display_text("<b>x</b>", 80);
        e.kind = display_text("<i>y</i>", 80);
        e.service_warnings = vec![display_text("<u>z</u>", 80)];
    }));
    let part = |html: &str, from: &str| {
        let at = html.find(from).expect("section");
        html[at..]
            .split("</section>")
            .next()
            .unwrap_or("")
            .to_owned()
    };
    for from in ["id=\"inb-guide-title\"", "id=\"inb-steps-title\""] {
        assert_eq!(part(&a, from), part(&b, from), "{from}");
    }
    let html = render(full_case(|_| {}));
    for want in [
        "How a shop reaches this computer",
        "Ask the shop instead (recommended)",
        "A tunnel you run yourself",
        "The company running the tunnel can see every message that passes, including customer names and addresses.",
        "Reyin does not run or recommend a tunnel provider.",
        "Opening a port on your router is not supported.",
        "Set this up in your shop (once)",
        "Send a test from the shop.",
    ] {
        assert!(
            html.contains(want) || html.contains(&want.replace('\'', "&#39;")),
            "{want}: {html}"
        );
    }
}

// ---- the refresh loop, in virtual time ----------------------------------------------------------------

#[derive(Props, Clone)]
struct Looped {
    api: Rc<FakeAutomationApi>,
}

impl PartialEq for Looped {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.api, &other.api)
    }
}

/// The real panel's tasks: the first read and the loop that reads again.
fn looped(p: Looped) -> Element {
    let sig = Sig::with_clock(|| NOW);
    use_hook(move || {
        let api: Rc<dyn AutomationApi> = p.api.clone();
        spawn(read_all(api.clone(), sig));
        spawn(refresh_loop(api, sig));
    });
    inbound_element(sig, EventHandler::new(|_| {}))
}

/// Mount the panel's tasks and let `secs` seconds of virtual time pass (the clock is paused, so
/// the waiting costs nothing), calling `at(seconds)` each second so a test can change the daemon.
fn run_for(api: &Rc<FakeAutomationApi>, secs: u64, mut at: impl FnMut(u64)) -> String {
    let mut dom = VirtualDom::new_with_props(looped, Looped { api: api.clone() });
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

fn count(api: &FakeAutomationApi, which: HubCall) -> usize {
    api.hub().calls().iter().filter(|c| **c == which).count()
}

#[test]
fn the_refresh_loop_reads_on_the_clock_and_stops_when_it_should() {
    use reyin_editor_core::screens::automation::hub::HubCallKind;
    // Listening with one connection (it opens by itself): one status and one log read at the
    // start, then one of each every 15 seconds: at 15, 30 and 45 within 50 seconds.
    let api = scripted();
    api.hub()
        .script(|s| s.connections = vec![(crow("harbor-shop"), false)]);
    let html = run_for(&api, 50, |_| {});
    assert!(html.contains("Shop events: harbor-shop"), "{html}");
    assert_eq!(count(&api, HubCall::HooksStatus), 4);
    assert_eq!(api.inbound().calls().len(), 4);
    assert_eq!(
        count(&api, HubCall::ListConnections),
        1,
        "the list is read once"
    );
    // Nothing listens: a minute apart.
    let api = scripted();
    api.hub().script(|s| {
        s.connections = vec![(crow("harbor-shop"), false)];
        s.hooks = Ok(HooksStatus::listener_off());
    });
    let _ = run_for(&api, 130, |_| {});
    assert_eq!(count(&api, HubCall::HooksStatus), 3, "start, 60 s, 120 s");
    // The service cannot be reached: one status read, and then nothing until Check again.
    let api = scripted();
    api.hub().script(|s| {
        s.failing = vec![(
            HubCallKind::HooksStatus,
            ApiError::new(ApiErrorKind::Transport),
        )];
    });
    let html = run_for(&api, 200, |_| {});
    assert!(html.contains("Check again"), "{html}");
    assert_eq!(count(&api, HubCall::HooksStatus), 1);
    assert_eq!(count(&api, HubCall::ListConnections), 0);
    assert!(api.inbound().calls().is_empty());
    // An error reading the list: nothing more either.
    let api = scripted();
    api.hub().script(|s| {
        s.failing = vec![(
            HubCallKind::ListConnections,
            ApiError::new(ApiErrorKind::Refused),
        )];
    });
    let html = run_for(&api, 200, |_| {});
    assert!(html.contains(ApiErrorKind::Refused.sentence()), "{html}");
    assert_eq!(count(&api, HubCall::HooksStatus), 1);
    assert_eq!(count(&api, HubCall::ListConnections), 1);
    // The service goes away between two rounds: that round makes no log read, and the loop ends.
    let api = scripted();
    api.hub()
        .script(|s| s.connections = vec![(crow("harbor-shop"), false)]);
    let fake = api.clone();
    let _ = run_for(&api, 100, move |second| {
        if second == 20 {
            fake.hub().script(|s| {
                s.failing = vec![(
                    HubCallKind::HooksStatus,
                    ApiError::new(ApiErrorKind::Transport),
                )];
            });
        }
    });
    assert_eq!(
        count(&api, HubCall::HooksStatus),
        3,
        "start, 15 s, 30 s (failed)"
    );
    assert_eq!(
        api.inbound().calls().len(),
        2,
        "start and 15 s; none after the failure"
    );
}

#[test]
fn an_empty_screen_finds_a_connection_added_later() {
    let api = Rc::new(FakeAutomationApi::new());
    let fake = api.clone();
    let html = run_for(&api, 70, move |second| {
        if second == 30 {
            fake.hub().script(|s| {
                s.connections = vec![(crow("harbor-shop"), false)];
                s.hooks = Ok(status(lo(), vec![hc("harbor-shop")]));
            });
        }
    });
    assert!(
        html.contains("harbor-shop") && !html.contains("No connections are set up yet"),
        "{html}"
    );
    // The empty rounds read only the list; the full read came when a connection showed up.
    assert_eq!(
        count(&api, HubCall::ListConnections),
        3,
        "start, 60 s empty... then the full read"
    );
}
