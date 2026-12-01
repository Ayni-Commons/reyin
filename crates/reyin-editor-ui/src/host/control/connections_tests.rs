//! The Connections adapter against the fake daemon of `tests.rs` (a socket in a temporary
//! directory, a canary token that must never print). Every reply carries hostile text, and some
//! carry a "secret" the daemon should never send: it must not reach a view-model, a `Debug`
//! output or the screen. The whole screen is run against the daemon and the methods it called are
//! recorded: all reads.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::tests::{CANARY, Reply, fake, good_info, local, new_api};
use super::*;
use crate::corpus_harness::assert_raw_corpus_inert;
use crate::screens::automation::connections::{
    ConnectionsView, Sig, connections_element, handle, read_all,
};
use dioxus::dioxus_core::Mutations;
use dioxus::prelude::*;
use reyin_editor_core::screens::automation::connections::ConnectionsApi;
use reyin_editor_core::screens::automation::connections_model::{
    ConnectionsAction, ConnectionsState, Detail,
};
use reyin_editor_core::screens::automation::hub::{ConnectionName, HubApi};
use reyin_editor_core::screens::automation::model::ConnectionView;
use reyin_editor_core::screens::{ApiErrorKind, AutomationApi, Cursor, PageRequest};
use serde_json::{Value, json};
use std::rc::Rc;
use std::sync::{Arc, Mutex as StdMutex};

const HOSTILE: &str = "<img src=x onerror=alert(1)>\u{202E}\n";
/// A made-up secret value that no screen, `Debug` output or view-model may ever hold.
const LEAK: &str = concat!("sk_live_", "CANARY_secret_value_0123456789");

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

/// A `connection.get` reply as the daemon builds it, with hostile text in every text field.
fn get_reply(raw: &str) -> Value {
    json!({
        "connection": raw,
        "preset": raw,
        "route": raw,
        "topics": [raw, 7, {"topic": raw}],
        "secret_present": {raw: true, "other": false},
        "egress_hosts": [raw],
        "quarantined": true
    })
}

#[test]
fn connection_detail_maps_fields_and_cleans_text() {
    local(async {
        let (daemon, seen) = recording(|request, _| match request["method"].as_str().unwrap() {
            "connection.get" => Reply::Result(get_reply(HOSTILE)),
            _ => Reply::Result(good_info()),
        });
        let api = new_api(Some(daemon.path.clone()));
        let id = name("harbor-shop");
        let detail = api.connection_detail(&id).await.expect("detail");
        // The name goes back to the daemon exactly as it came.
        let get = seen
            .lock()
            .unwrap()
            .iter()
            .find(|r| r["method"] == "connection.get")
            .cloned()
            .unwrap();
        assert_eq!(get["params"]["connection"], "harbor-shop");
        assert_eq!(detail.id, id);
        assert_eq!(detail.quarantined, Some(true));
        // One topic: only a string is a flow id; a number and an object are skipped.
        assert_eq!(detail.topics.len(), 1);
        assert_eq!(detail.credentials.len(), 2);
        assert_eq!(detail.egress_hosts.len(), 1);
        for text in [&detail.name, &detail.preset, &detail.route]
            .into_iter()
            .chain(&detail.topics)
            .chain(&detail.egress_hosts)
            .chain(detail.credentials.iter().map(|c| &c.label))
        {
            assert!(
                !text.as_str().contains('\u{202E}') && !text.as_str().contains('\n'),
                "{text:?}"
            );
        }
        assert_eq!(detail.name.as_str(), "<img src=x onerror=alert(1)> ");
        // Neither the detail nor the adapter shows the token.
        let debug = format!("{detail:?} {api:?}");
        assert!(!debug.contains(CANARY), "{debug}");
        // A reply with nothing in it is a detail with nothing in it, and the name shown is the one
        // asked for.
        let (daemon, _) = recording(|_, _| Reply::Result(json!({})));
        let api = new_api(Some(daemon.path.clone()));
        let detail = api.connection_detail(&name("quiet")).await.expect("detail");
        assert_eq!(detail.name.as_str(), "quiet");
        assert!(detail.credentials.is_empty() && detail.egress_hosts.is_empty());
        assert_eq!(detail.quarantined, None);
        // Nothing said about secrets is "not reported", never "refers to no secret"; an empty
        // object is the service saying there is none.
        assert!(detail.credentials_unreported);
        let (daemon, _) = recording(|_, _| Reply::Result(json!({"secret_present": {}})));
        let api = new_api(Some(daemon.path.clone()));
        let none = api.connection_detail(&name("c")).await.expect("detail");
        assert!(none.credentials.is_empty() && !none.credentials_unreported);
        let (daemon, _) = recording(|_, _| Reply::Result(json!({"secret_present": null})));
        let api = new_api(Some(daemon.path.clone()));
        let null = api.connection_detail(&name("c")).await.expect("detail");
        assert!(null.credentials_unreported);
    });
}

#[test]
fn secret_present_booleans_only_even_if_a_value_is_sent() {
    local(async {
        // A daemon that wrongly sends a value: in the place of a boolean, as a second member and
        // as a member of its own. None of it may reach the view-model or its Debug output.
        let (daemon, _) = recording(|request, _| match request["method"].as_str().unwrap() {
            "connection.get" => Reply::Result(json!({
                "connection": "c",
                "preset": "shopify",
                "secret_present": {"signing": LEAK, "api": true, "nested": {"value": LEAK}, "n": 1},
                "secret": LEAK,
                "token": LEAK,
                "secret_value": LEAK,
                "quarantined": false
            })),
            _ => Reply::Result(good_info()),
        });
        let api = new_api(Some(daemon.path.clone()));
        let detail = api.connection_detail(&name("c")).await.expect("detail");
        let by_label = |label: &str| {
            detail
                .credentials
                .iter()
                .find(|c| c.label.as_str() == label)
                .map(|c| c.secret_present)
        };
        // Only a boolean true is "present"; anything else is "not present" and is dropped.
        assert_eq!(by_label("api"), Some(true));
        assert_eq!(by_label("signing"), Some(false));
        assert_eq!(by_label("nested"), Some(false));
        assert_eq!(by_label("n"), Some(false));
        assert!(!detail.secrets_complete());
        let shown = format!("{detail:?}");
        assert!(
            !shown.contains(LEAK) && !shown.contains("CANARY"),
            "{shown}"
        );
        // The value is not on the screen either.
        let html = {
            let mut dom = VirtualDom::new_with_props(
                crate::screens::automation::connections::tests_support::shown,
                detail.clone(),
            );
            dom.rebuild_in_place();
            dioxus_ssr::render(&dom)
        };
        assert!(!html.contains(LEAK) && !html.contains("CANARY"), "{html}");
        assert!(html.contains("signing</span> \u{2013} missing"), "{html}");

        // A single answer that is a string, not an object or a boolean: one missing credential
        // (never "refers to no secret"), and the value is dropped.
        let (daemon, _) = recording(|request, _| match request["method"].as_str().unwrap() {
            "connection.get" => Reply::Result(json!({"connection": "c", "secret_present": LEAK})),
            _ => Reply::Result(good_info()),
        });
        let api = new_api(Some(daemon.path.clone()));
        let detail = api.connection_detail(&name("c")).await.expect("detail");
        assert_eq!(detail.credentials.len(), 1);
        assert!(!detail.credentials[0].secret_present);
        assert!(!detail.secrets_complete());
        assert!(!format!("{detail:?}").contains(LEAK));
        // A single boolean is one secret.
        let (daemon, _) = recording(|request, _| match request["method"].as_str().unwrap() {
            "connection.get" => Reply::Result(json!({"connection": "c", "secret_present": true})),
            _ => Reply::Result(good_info()),
        });
        let api = new_api(Some(daemon.path.clone()));
        let detail = api.connection_detail(&name("c")).await.expect("detail");
        assert_eq!(detail.credentials.len(), 1);
        assert!(detail.credentials[0].secret_present);
        // The list is the same: a value where `secret_present` belongs is "not present".
        let (daemon, _) = recording(|request, _| match request["method"].as_str().unwrap() {
            "connection.list" => Reply::Result(json!({"connections": [
                {"connection": "c", "preset": "p", "secret_present": LEAK, "secret": LEAK, "flows": 1}
            ], "next_cursor": null})),
            _ => Reply::Result(good_info()),
        });
        let api = new_api(Some(daemon.path.clone()));
        let page = api
            .list_connections(PageRequest::control(25), None)
            .await
            .expect("page");
        assert!(!page.items()[0].secret_present);
        assert!(!format!("{page:?}").contains(LEAK));
    });
}

#[test]
fn list_pages_within_100() {
    local(async {
        let (daemon, seen) = recording(|request, _| {
            // A daemon that ignores the limit and sends 150 rows.
            if request["method"] == "connection.list" {
                let rows: Vec<Value> = (0..150)
                    .map(|i| json!({"connection": format!("c{i}"), "preset": "p", "secret_present": true, "flows": 0}))
                    .collect();
                Reply::Result(json!({"connections": rows, "next_cursor": "150"}))
            } else {
                Reply::Result(good_info())
            }
        });
        let api = new_api(Some(daemon.path.clone()));
        let page = api
            .list_connections(
                PageRequest::control(u32::MAX),
                Some(Cursor::new("77".into())),
            )
            .await
            .expect("page");
        assert_eq!(page.items().len(), 100);
        let page = api
            .list_connections(PageRequest::control(25), None)
            .await
            .expect("page");
        assert_eq!(page.items().len(), 25);
        let seen = seen.lock().unwrap();
        let lists: Vec<&Value> = seen
            .iter()
            .filter(|r| r["method"] == "connection.list")
            .collect();
        assert_eq!(lists[0]["params"]["limit"], 100);
        assert_eq!(lists[0]["params"]["cursor"], "77");
        assert_eq!(lists[1]["params"]["limit"], 25);
    });
}

#[test]
fn a_missing_feature_is_unavailable_without_a_call() {
    local(async {
        // No transport on this platform: the detail is "unavailable" and nothing is connected.
        let api = new_api(None);
        let error = api.connection_detail(&name("c")).await.unwrap_err();
        assert_eq!(error.kind, ApiErrorKind::Unavailable);
        assert_eq!(error.code, Some(ApiError::CODE_NOT_ON_THIS_PLATFORM));
        // A connection that is not defined: the daemon says so, and the screen gets a fixed
        // sentence of the kind, never the daemon's text.
        let (daemon, _) = recording(|request, _| match request["method"].as_str().unwrap() {
            "connection.get" => Reply::Err(-32010, "unknown connection <script>alert(1)</script>"),
            _ => Reply::Result(good_info()),
        });
        let api = new_api(Some(daemon.path.clone()));
        let error = api.connection_detail(&name("gone")).await.unwrap_err();
        assert!(!format!("{error:?}").contains("script"), "{error:?}");
        assert_eq!(error.message.as_str(), error.kind.sentence());
    });
}

// ---- the whole screen, against the daemon -------------------------------------------------------

#[derive(Props, Clone)]
struct Drive {
    api: Rc<dyn AutomationApi>,
    actions: Vec<ConnectionsAction>,
}

impl PartialEq for Drive {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.api, &other.api) && self.actions == other.actions
    }
}

fn drive(p: Drive) -> Element {
    let sig = Sig::new();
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
    connections_element(sig, EventHandler::new(|_| {}))
}

#[test]
fn adapter_calls_no_mutating_method() {
    local(async {
        let (daemon, seen) = recording(|request, _| match request["method"].as_str().unwrap() {
            "connection.list" => Reply::Result(json!({"connections": [
                {"connection": "harbor-shop", "preset": "shopify", "secret_present": false, "flows": 2},
                {"connection": "rates-api", "preset": "http", "secret_present": true, "flows": 0}
            ], "next_cursor": "2"})),
            "connection.get" => Reply::Result(get_reply("harbor-shop")),
            "hooks.status" => Reply::Result(json!({
                "listener": {"state": "listening", "bind": "127.0.0.1:8633"},
                "connections": [{"connection": "harbor-shop", "queue_depth": 4}], "warnings": []
            })),
            _ => Reply::Result(good_info()),
        });
        let api: Rc<dyn AutomationApi> = Rc::new(new_api(Some(daemon.path.clone())));
        // Every action the screen can make, in an order that exercises each.
        let actions = vec![
            ConnectionsAction::Open(name("harbor-shop")),
            ConnectionsAction::Close,
            ConnectionsAction::Open(name("rates-api")),
            ConnectionsAction::MoreRows,
            ConnectionsAction::Reload,
            ConnectionsAction::OpenFlows,
            ConnectionsAction::Open(name("harbor-shop")),
        ];
        let mut dom = VirtualDom::new_with_props(drive, Drive { api, actions });
        dom.rebuild_in_place();
        for _ in 0..60 {
            let _ = tokio::time::timeout(std::time::Duration::from_millis(10), dom.wait_for_work())
                .await;
            dom.render_immediate(&mut Mutations::default());
        }
        let html = dioxus_ssr::render(&dom);
        assert!(
            html.contains("harbor-shop") && html.contains("Messages arrive at"),
            "{html}"
        );
        // The methods the screen called: a short list of reads, and nothing else.
        let called = methods(&seen);
        assert!(called.iter().any(|m| m == "connection.get"), "{called:?}");
        for method in &called {
            assert!(
                [
                    "auth",
                    "api.info",
                    "connection.list",
                    "connection.get",
                    "hooks.status"
                ]
                .contains(&method.as_str()),
                "the screen called {method}: {called:?}"
            );
        }
        // And none of them is a method the unconfirmed or confirmed lists carry.
        for method in UNCONFIRMED_MUTATIONS {
            assert!(!called.iter().any(|m| m == method), "{method}");
        }
        for method in [
            "connection.quarantine",
            "connection.release",
            "connection.put",
            "hooks.check_secret",
            "hooks.purge",
        ] {
            assert!(!called.iter().any(|m| m == method), "{method}");
        }
        assert!(!format!("{called:?}").contains(CANARY));
        drop(daemon);
    });
}

fn view_of(p: ShownCase) -> Element {
    rsx! {
        ConnectionsView {
            state: ConnectionsState::List,
            rows: p.rows,
            more: false,
            detail: p.detail,
            on_event: |_: ConnectionsAction| {},
        }
    }
}

#[derive(Props, Clone, PartialEq)]
struct ShownCase {
    rows: Vec<ConnectionView>,
    detail: Detail,
}

#[test]
fn hostile_connections_through_the_real_adapter_is_inert() {
    // Every text field of the list and of one connection carries the raw corpus string (control
    // characters and all); the real adapter parses it, the real screen draws what the adapter
    // gave. The per-field labels (`Type.field`) that `tests/corpus_fields.rs` requires are in
    // `screens/automation/connections/tests.rs`.
    assert_raw_corpus_inert(
        "the connections screen through the real adapter: every text field of both replies",
        |raw| {
            let raw = raw.to_owned();
            local(async move {
                let hostile = raw.clone();
                let (daemon, _) = recording(move |request, _| {
                    match request["method"].as_str().unwrap() {
                        "connection.list" => Reply::Result(json!({"connections": [
                            {"connection": hostile, "preset": hostile, "secret_present": true, "flows": 1}
                        ], "next_cursor": null})),
                        "connection.get" => Reply::Result(get_reply(&hostile)),
                        _ => Reply::Result(good_info()),
                    }
                });
                let api = new_api(Some(daemon.path.clone()));
                let page = api
                    .list_connections(PageRequest::control(25), None)
                    .await
                    .unwrap();
                let row = page.items()[0].clone();
                let detail = api.connection_detail(&row.id).await.unwrap();
                let rows = vec![ConnectionView {
                    row,
                    quarantined: Some(true),
                    queue_depth: Some(1),
                    queue_capped: false,
                }];
                VirtualDom::new_with_props(
                    view_of,
                    ShownCase {
                        rows,
                        detail: Detail::Shown(Box::new(detail)),
                    },
                )
            })
        },
    );
}
