//! The Inbound endpoints adapter against the fake daemon of `tests.rs` (a socket in a temporary
//! directory, a canary token that must never print). Every reply carries hostile text, and some
//! carry things the daemon never sends (a body, a header): they must not reach a view-model, a
//! `Debug` output or the screen. The whole screen is run against the daemon and the methods it
//! called are recorded: all reads.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::tests::{CANARY, Reply, fake, good_info, local, new_api};
use super::*;
use crate::corpus_harness::assert_raw_corpus_inert;
use crate::screens::automation::inbound::{
    InboundView, OpenView, Sig, handle, inbound_element, read_all,
};
use dioxus::dioxus_core::Mutations;
use dioxus::prelude::*;
use reyin_editor_core::screens::automation::hub::{ConnectionName, HubApi, ListenerState};
use reyin_editor_core::screens::automation::inbound::{
    DeliveryFilter, DeliveryState, DropReason, InboundApi, StateFilter,
};
use reyin_editor_core::screens::automation::inbound_model::{
    InboundAction, InboundModel, InboundState, read_note,
};
use reyin_editor_core::screens::{ApiErrorKind, AutomationApi, Cursor, PageRequest};
use serde_json::{Value, json};
use std::rc::Rc;
use std::sync::{Arc, Mutex as StdMutex};

const HOSTILE: &str = "<img src=x onerror=alert(1)>\u{202E}\n";
/// A made-up body or header value that no screen, `Debug` output or view-model may ever hold.
const LEAK: &str = "buyer_CANARY_body_value_0123456789";

type Seen = Arc<StdMutex<Vec<Value>>>;

/// A fake daemon that records every request after `auth` and answers with `answer`.
fn recording(
    answer: impl Fn(&Value, usize) -> Reply + Send + Sync + 'static,
) -> (super::tests::Fake, Seen) {
    let seen: Seen = Arc::new(StdMutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    let daemon = fake(move |request, n| {
        log.lock().unwrap().push(request.clone());
        answer(request, n)
    });
    (daemon, seen)
}

fn methods(seen: &Seen) -> Vec<String> {
    seen.lock()
        .unwrap()
        .iter()
        .map(|r| r["method"].as_str().unwrap().to_owned())
        .collect()
}

fn name(text: &str) -> ConnectionName {
    ConnectionName::new(text.to_owned())
}

/// A `hooks.deliveries` row as the daemon builds it, with hostile text in every text field.
fn row(raw: &str, n: u64) -> Value {
    json!({
        "delivery_id": raw,
        "topic": raw,
        "received_at": 1_700_000_000 + n,
        "state": "done",
        "body_bytes": 1234,
        "body_sha256": format!("0123456789abcdef{raw}"),
    })
}

#[test]
fn deliveries_map_rows_and_clean_text() {
    local(async {
        let (daemon, seen) = recording(|request, _| match request["method"].as_str().unwrap() {
            "hooks.deliveries" => Reply::Result(json!({
                "deliveries": [
                    row(HOSTILE, 1),
                    // Members the daemon never sends: they are never copied.
                    {"delivery_id": "dlv_2", "topic": "t", "received_at": 5, "state": "dropped_operator",
                     "body_bytes": 7, "body_sha256": "aa", "body": LEAK, "headers": {"x": LEAK}, "dedupe_key": LEAK},
                    {"delivery_id": "dlv_3", "topic": "t", "received_at": 6, "state": "pending",
                     "body_bytes": 7, "body_sha256": "bb"},
                    {"delivery_id": "dlv_4", "topic": "t", "received_at": 6, "state": "dropped_from_the_future",
                     "body_bytes": 7, "body_sha256": "cc"},
                    {"delivery_id": "dlv_5", "topic": "t", "received_at": 6, "state": "teleported",
                     "body_bytes": 7, "body_sha256": "dd"},
                    // No id: skipped, it could not be told from another row.
                    {"topic": "t", "state": "done"},
                    // Wrong types are read as nothing, not as text.
                    {"delivery_id": "dlv_6", "topic": 7, "received_at": "soon", "state": 3, "body_bytes": "big", "body_sha256": null},
                ],
                "next_cursor": "dlv_6"
            })),
            _ => Reply::Result(good_info()),
        });
        let api = new_api(Some(daemon.path.clone()));
        let id = name("harbor-shop");
        let page = api
            .deliveries(&id, None, PageRequest::control(25), None)
            .await
            .expect("page");
        // The name goes back to the daemon exactly as it came, with the page size.
        let call = seen
            .lock()
            .unwrap()
            .iter()
            .find(|r| r["method"] == "hooks.deliveries")
            .cloned()
            .unwrap();
        assert_eq!(call["params"]["connection"], "harbor-shop");
        assert_eq!(call["params"]["limit"], 25);
        assert!(call["params"].get("cursor").is_none() && call["params"].get("states").is_none());
        let rows = page.items();
        assert_eq!(rows.len(), 6, "the row without an id is skipped");
        assert_eq!(page.next.as_ref().map(Cursor::as_str), Some("dlv_6"));
        for text in [&rows[0].id, &rows[0].topic, &rows[0].hash_short] {
            assert!(
                !text.as_str().contains('\u{202E}') && !text.as_str().contains('\n'),
                "{text:?}"
            );
        }
        assert_eq!(rows[0].id.as_str(), "<img src=x onerror=alert(1)> ");
        assert_eq!(rows[0].hash_short.as_str(), "01234567");
        assert_eq!(rows[0].received_at, 1_700_000_001);
        assert_eq!(rows[0].body_bytes, 1234);
        assert_eq!(rows[1].state, DeliveryState::Dropped(DropReason::Operator));
        assert_eq!(rows[2].state, DeliveryState::Pending);
        // A reason and a state this version does not know: generic, the word kept for Details.
        assert!(
            matches!(&rows[3].state, DeliveryState::Dropped(DropReason::Other(w)) if w.as_str() == "from_the_future")
        );
        assert!(matches!(&rows[4].state, DeliveryState::Other(w) if w.as_str() == "teleported"));
        // Wrong types: empty text and zero, never a panic.
        assert_eq!(rows[5].topic.as_str(), "");
        assert_eq!(rows[5].received_at, 0);
        assert!(matches!(&rows[5].state, DeliveryState::Other(_)));
        // Nothing of a body or a header, and not the token.
        let debug = format!("{page:?} {api:?}");
        assert!(!debug.contains(LEAK) && !debug.contains(CANARY), "{debug}");
        // A reply with nothing in it is a page with nothing in it.
        let (daemon, _) = recording(|_, _| Reply::Result(json!({})));
        let api = new_api(Some(daemon.path.clone()));
        let empty = api
            .deliveries(&id, None, PageRequest::control(25), None)
            .await
            .expect("page");
        assert!(empty.items().is_empty() && empty.next.is_none());
    });
}

#[test]
fn deliveries_page_by_cursor_within_100() {
    local(async {
        let (daemon, seen) = recording(|request, _| {
            // A daemon that ignores the limit and sends 150 rows.
            if request["method"] == "hooks.deliveries" {
                let rows: Vec<Value> = (0..150).map(|i| row(&format!("dlv_{i}"), i)).collect();
                Reply::Result(json!({"deliveries": rows, "next_cursor": "dlv_149"}))
            } else {
                Reply::Result(good_info())
            }
        });
        let api = new_api(Some(daemon.path.clone()));
        let id = name("harbor-shop");
        let page = api
            .deliveries(
                &id,
                None,
                PageRequest::control(u32::MAX),
                Some(Cursor::new("dlv_77".into())),
            )
            .await
            .expect("page");
        assert_eq!(page.items().len(), 100);
        let page = api
            .deliveries(&id, None, PageRequest::control(25), None)
            .await
            .expect("page");
        assert_eq!(page.items().len(), 25);
        // A filter goes as the daemon's words.
        let _ = api
            .deliveries(
                &id,
                Some(DeliveryFilter {
                    states: vec![StateFilter::Pending, StateFilter::Dropped],
                }),
                PageRequest::control(10),
                None,
            )
            .await
            .expect("page");
        // An empty filter is no filter.
        let _ = api
            .deliveries(
                &id,
                Some(DeliveryFilter::default()),
                PageRequest::control(10),
                None,
            )
            .await
            .expect("page");
        let seen = seen.lock().unwrap();
        let lists: Vec<&Value> = seen
            .iter()
            .filter(|r| r["method"] == "hooks.deliveries")
            .collect();
        assert_eq!(lists[0]["params"]["limit"], 100);
        assert_eq!(lists[0]["params"]["cursor"], "dlv_77");
        assert_eq!(lists[1]["params"]["limit"], 25);
        assert_eq!(lists[2]["params"]["states"], json!(["pending", "dropped"]));
        assert!(lists[3]["params"].get("states").is_none());
    });
}

#[test]
fn status_and_log_work_when_the_listener_is_down() {
    local(async {
        // The daemon has no listener: `hooks.status` is -32070, `hooks.deliveries` still reads.
        let (daemon, _) = recording(|request, _| match request["method"].as_str().unwrap() {
            "hooks.status" => Reply::Err(-32070, "no connection is configured"),
            "hooks.deliveries" => {
                Reply::Result(json!({"deliveries": [row("dlv_1", 1)], "next_cursor": null}))
            }
            _ => Reply::Result(good_info()),
        });
        let api = new_api(Some(daemon.path.clone()));
        let status = api.hooks_status().await.expect("an answer, not an error");
        assert_eq!(status.listener.state, ListenerState::NotRunning);
        assert!(status.connections.is_empty());
        let page = api
            .deliveries(&name("harbor-shop"), None, PageRequest::control(25), None)
            .await
            .expect("rows still read");
        assert_eq!(page.items().len(), 1);
        // The state word of a listener this version does not know: Other, with the word for Details.
        let (daemon, _) = recording(|request, _| match request["method"].as_str().unwrap() {
            "hooks.status" => Reply::Result(json!({
                "listener": {"state": HOSTILE, "bind": "127.0.0.1:8633"}, "connections": [], "warnings": []
            })),
            _ => Reply::Result(good_info()),
        });
        let api = new_api(Some(daemon.path.clone()));
        let status = api.hooks_status().await.expect("status");
        assert_eq!(status.listener.state, ListenerState::Other);
        let word = status.listener.state_word.expect("the word for Details");
        assert_eq!(word.as_str(), "<img src=x onerror=alert(1)> ");
        // A state it knows has no word.
        let (daemon, _) = recording(|request, _| match request["method"].as_str().unwrap() {
            "hooks.status" => {
                Reply::Result(json!({"listener": {"state": "listening", "bind": "127.0.0.1:8633"}}))
            }
            _ => Reply::Result(good_info()),
        });
        let api = new_api(Some(daemon.path.clone()));
        let status = api.hooks_status().await.expect("status");
        assert_eq!(status.listener.state, ListenerState::Listening);
        assert!(status.listener.state_word.is_none());
    });
}

#[test]
fn a_missing_feature_is_unavailable_without_a_call() {
    local(async {
        // No transport on this platform: the log is "unavailable" and nothing is connected.
        let api = new_api(None);
        let error = api
            .deliveries(&name("c"), None, PageRequest::control(25), None)
            .await
            .unwrap_err();
        assert_eq!(error.kind, ApiErrorKind::Unavailable);
        assert_eq!(
            error.code,
            Some(reyin_editor_core::screens::ApiError::CODE_NOT_ON_THIS_PLATFORM)
        );
        // A connection that is not defined: the daemon says so, and the screen gets a fixed
        // sentence of the kind, never the daemon's text.
        let (daemon, _) = recording(|request, _| match request["method"].as_str().unwrap() {
            "hooks.deliveries" => {
                Reply::Err(-32010, "unknown connection <script>alert(1)</script>")
            }
            _ => Reply::Result(good_info()),
        });
        let api = new_api(Some(daemon.path.clone()));
        let error = api
            .deliveries(&name("gone"), None, PageRequest::control(25), None)
            .await
            .unwrap_err();
        assert!(!format!("{error:?}").contains("script"), "{error:?}");
        assert_eq!(error.message.as_str(), error.kind.sentence());
    });
}

// ---- the whole screen, against the daemon -------------------------------------------------------

#[derive(Props, Clone)]
struct Drive {
    api: Rc<dyn AutomationApi>,
    actions: Vec<InboundAction>,
}

impl PartialEq for Drive {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.api, &other.api) && self.actions == other.actions
    }
}

fn drive(p: Drive) -> Element {
    let sig = Sig::with_clock(|| 1_700_000_100);
    use_hook(move || {
        let api = p.api.clone();
        let actions = p.actions.clone();
        spawn(async move {
            read_all(api.clone(), sig).await;
            for action in actions {
                handle(api.clone(), sig, action).await;
            }
        });
    });
    inbound_element(sig, EventHandler::new(|_| {}))
}

#[test]
fn adapter_calls_no_mutating_method() {
    local(async {
        let (daemon, seen) = recording(|request, _| match request["method"].as_str().unwrap() {
            "connection.list" => Reply::Result(json!({"connections": [
                {"connection": "harbor-shop", "preset": "shopify", "secret_present": true, "flows": 2},
                {"connection": "harbor-woo", "preset": "woocommerce", "secret_present": true, "flows": 0}
            ], "next_cursor": "2"})),
            "hooks.status" => Reply::Result(json!({
                "listener": {"state": "listening", "bind": "127.0.0.1:8633"},
                "connections": [{"connection": "harbor-shop", "accepted": 3, "queue_depth": 4,
                    "polling": [{"topic": "orders", "role": "reconcile", "every_secs": 900, "state": "idle"}]}],
                "warnings": []
            })),
            "hooks.deliveries" => Reply::Result(json!({
                "deliveries": (0..30).map(|i| row(&format!("dlv_{i}"), i)).collect::<Vec<_>>(),
                "next_cursor": "dlv_29"
            })),
            _ => Reply::Result(good_info()),
        });
        let api: Rc<dyn AutomationApi> = Rc::new(new_api(Some(daemon.path.clone())));
        // Every action the screen can make, in an order that exercises each.
        let actions = vec![
            InboundAction::Open(name("harbor-shop")),
            InboundAction::MoreLog,
            InboundAction::ReloadLog,
            InboundAction::Close,
            InboundAction::Open(name("harbor-woo")),
            InboundAction::MoreConnections,
            InboundAction::Reload,
            InboundAction::OpenConnections,
            InboundAction::Open(name("harbor-shop")),
        ];
        let mut dom = VirtualDom::new_with_props(drive, Drive { api, actions });
        dom.rebuild_in_place();
        for _ in 0..80 {
            let _ = tokio::time::timeout(std::time::Duration::from_millis(10), dom.wait_for_work())
                .await;
            dom.render_immediate(&mut Mutations::default());
        }
        let html = dioxus_ssr::render(&dom);
        assert!(
            html.contains("Shop events: harbor-shop") && html.contains("Delivery log"),
            "{html}"
        );
        assert!(
            html.contains("http://127.0.0.1:8633/hooks/harbor-shop"),
            "{html}"
        );
        // The methods the screen called: a short list of reads, and nothing else.
        let called = methods(&seen);
        assert!(called.iter().any(|m| m == "hooks.deliveries"), "{called:?}");
        assert!(called.iter().any(|m| m == "hooks.status"), "{called:?}");
        for method in &called {
            assert!(
                [
                    "auth",
                    "api.info",
                    "connection.list",
                    "hooks.status",
                    "hooks.deliveries"
                ]
                .contains(&method.as_str()),
                "the screen called {method}: {called:?}"
            );
        }
        // And none of them is a method the unconfirmed or confirmed lists carry, nor the two this
        // screen leaves out because they change things.
        for method in UNCONFIRMED_MUTATIONS {
            assert!(!called.iter().any(|m| m == method), "{method}");
        }
        for method in [
            "hooks.purge",
            "hooks.poll_now",
            "hooks.check_secret",
            "connection.quarantine",
            "connection.release",
            "connection.put",
            "automation.pause",
            "automation.resume",
        ] {
            assert!(!called.iter().any(|m| m == method), "{method}");
        }
        assert!(!format!("{called:?}").contains(CANARY));
        drop(daemon);
    });
}

fn view_of(p: ShownCase) -> Element {
    rsx! {
        InboundView {
            state: p.state,
            rows: p.rows,
            more: false,
            open: p.open,
            on_event: |_: InboundAction| {},
        }
    }
}

#[derive(Props, Clone, PartialEq)]
struct ShownCase {
    state: InboundState,
    rows: Vec<reyin_editor_core::screens::automation::inbound_model::RowView>,
    open: Option<OpenView>,
}

#[test]
fn hostile_endpoints_through_the_real_adapter_is_inert() {
    // Every text field of the three replies carries the raw corpus string (control characters and
    // all); the real adapter parses it, the real screen draws what the adapter gave. The per-field
    // labels (`Type.field`) that `tests/corpus_fields.rs` requires are in
    // `screens/automation/inbound/tests.rs`.
    assert_raw_corpus_inert(
        "the inbound screen through the real adapter: every text field of the three replies",
        |raw| {
            let raw = raw.to_owned();
            local(async move {
                let hostile = raw.clone();
                let (daemon, _) = recording(move |request, _| {
                    match request["method"].as_str().unwrap() {
                        "connection.list" => Reply::Result(json!({"connections": [
                        {"connection": "hostile", "preset": hostile, "secret_present": true, "flows": 1}
                    ], "next_cursor": null})),
                        "hooks.status" => Reply::Result(json!({
                            "listener": {"state": "listening", "bind": hostile, "tls": true, "tls_not_after": 1_700_900_000},
                            "connections": [{
                                "connection": "hostile", "accepted": 1, "duplicate": 1,
                                "rejected": {"auth": 20, "rate_limited": 2, hostile.clone(): 3},
                                "secret_ok": true, "queue_depth": 1, "expiring_soon": 1, "clock_skew_ms": 540000,
                                "polling": [{"topic": hostile, "role": "poll", "every_secs": 900, "state": "backoff",
                                             "consecutive_failures": 2, "last_error": hostile, "last_success_at": 1_700_000_000}]
                            }],
                            "warnings": [hostile]
                        })),
                        "hooks.deliveries" => Reply::Result(json!({"deliveries": [
                        {"delivery_id": hostile, "topic": hostile, "received_at": 1_700_000_000, "state": hostile,
                         "body_bytes": 1, "body_sha256": hostile},
                        {"delivery_id": "d2", "topic": hostile, "received_at": 1_700_000_001,
                         "state": format!("dropped_{hostile}"), "body_bytes": 1, "body_sha256": hostile}
                    ], "next_cursor": null})),
                        _ => Reply::Result(good_info()),
                    }
                });
                let api = new_api(Some(daemon.path.clone()));
                let status = api.hooks_status().await.unwrap();
                let rows = api
                    .list_connections(PageRequest::control(25), None)
                    .await
                    .unwrap();
                let id = rows.items()[0].id.clone();
                let log = api
                    .deliveries(&id, None, PageRequest::control(25), None)
                    .await
                    .unwrap();
                let mut model = InboundModel::new();
                model.begin_read(true);
                let g = model.list_generation();
                model.apply_status(g, Ok(status), 1_700_000_100);
                model.apply_page(g, &rows);
                assert!(model.open(&id));
                let g = model.generation();
                model.apply_log_first(&id, g, Ok(log));
                VirtualDom::new_with_props(
                    view_of,
                    ShownCase {
                        state: model.state(),
                        rows: model.row_views(),
                        open: model.endpoint(1_700_000_100).map(|endpoint| OpenView {
                            endpoint,
                            log: model.log().cloned(),
                            read_note: read_note(model.read_at()),
                        }),
                    },
                )
            })
        },
    );
}
