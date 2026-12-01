//! The flow glue (HK-P7, HK-E24, HK-E25): the field map, event kinds, hints that never become
//! events, and the reconcile rule.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use reyin_flow::testing::{ManualClock, RecordingSink};
use reyin_flow::{Delivery, DeliveryOutcome, FlowId, Timestamp, TriggerKind};
use reyin_hooks::flow_glue::{EventShaper, FieldMap, poll_section};
use reyin_hooks::inbound::{DeliveryKind, DeliveryState, DeliveryStore, HandOff, MemoryStore};
use reyin_hooks::poll::{HintHandle, HintRouter, PollConfigError};
use reyin_hooks::preset::{PlatformPreset, Presets, VerifyStatus};
use reyin_hooks::testkit::{ctx, delivery};
use reyin_hooks::{ConnectionId, Topic};
use serde_json::json;

fn conn() -> ConnectionId {
    ConnectionId::parse("shop").unwrap()
}

fn shopify() -> PlatformPreset {
    Presets::builtin().unwrap().get("shopify").unwrap().clone()
}

#[test]
fn field_map_keeps_only_named_scalars_and_normalises_times() {
    let m = FieldMap::from_preset(&shopify()).unwrap();
    let raw = json!({
        "id": 1001, "name": "#1001", "updated_at": "2023-11-14T22:13:20Z",
        "email": "a@example.test", "customer": {"secret": "x"}, "note": "ignored"
    });
    assert_eq!(
        m.apply(&raw).unwrap(),
        json!({"order_id": 1001, "order_name": "#1001", "updated_at": 1_700_000_000, "email": "a@example.test"})
    );
    // Objects, arrays, floats and over-long strings are not carried.
    let odd = json!({"id": 1.5, "name": {"a": 1}, "updated_at": [1], "email": "x".repeat(5000)});
    assert_eq!(m.apply(&odd), None, "no usable output: fail closed");
    assert_eq!(m.apply(&json!([1, 2])), None);
    assert_eq!(m.apply(&json!("text")), None);
    // Missing outputs are left out, not null.
    assert_eq!(m.apply(&json!({"id": 5})).unwrap(), json!({"order_id": 5}));
}

#[test]
fn reconcile_enabled_only_with_preset_poll() {
    assert!(poll_section(&shopify()).is_ok());
    let mut v: serde_json::Value =
        serde_json::from_str(include_str!("../presets/shopify.json")).unwrap();
    v.as_object_mut().unwrap().remove("poll");
    v["verify_status"].as_object_mut().unwrap().remove("poll");
    let preset = PlatformPreset::from_json(v.to_string().as_bytes()).unwrap();
    assert_eq!(poll_section(&preset).unwrap_err(), PollConfigError::NoPoll);
    assert!(FieldMap::from_preset(&preset).is_some());
}

#[test]
fn poll_paths_stay_unverified() {
    for id in ["shopify", "woocommerce"] {
        let p = Presets::builtin().unwrap().get(id).unwrap().clone();
        assert_eq!(p.status("poll"), Some(VerifyStatus::Unverified), "{id}");
        assert_eq!(
            p.status("field_map"),
            Some(VerifyStatus::Unverified),
            "{id}"
        );
        assert!(p.has_unverified());
    }
}

#[test]
fn event_kind_matches_flow_trigger() {
    let shaper = EventShaper::new(Arc::new(HintRouter::new()));
    let resource = Topic::parse("orders").unwrap();
    shaper.bind(&conn(), None, [resource.clone()]).unwrap();
    let paid = Topic::parse("orders/paid").unwrap();
    let (k, _) = shaper.shape(&conn(), &resource, json!({"id": 1})).unwrap();
    assert_eq!(k, TriggerKind::Poll, "a poll flow names a resource");
    let (k, _) = shaper.shape(&conn(), &paid, json!({"id": 1})).unwrap();
    assert_eq!(
        k,
        TriggerKind::Webhook,
        "a webhook flow, also for a reconcile poll"
    );
    // An unbound connection is passed through unchanged as a webhook.
    let other = ConnectionId::parse("other").unwrap();
    let (k, p) = shaper.shape(&other, &resource, json!({"id": 1})).unwrap();
    assert_eq!((k, p), (TriggerKind::Webhook, json!({"id": 1})));
}

#[test]
fn the_shaper_is_bounded() {
    let shaper = EventShaper::new(Arc::new(HintRouter::new()));
    for i in 0..256 {
        shaper
            .bind(&ConnectionId::parse(&format!("c{i}")).unwrap(), None, [])
            .unwrap();
    }
    assert_eq!(
        shaper.bind(&ConnectionId::parse("one-more").unwrap(), None, []),
        Err(PollConfigError::TooMany)
    );
    shaper
        .bind(&ConnectionId::parse("c1").unwrap(), None, [])
        .unwrap();
}

#[tokio::test]
async fn hint_body_never_reaches_flow() {
    let store = Arc::new(MemoryStore::new());
    let sink = Arc::new(RecordingSink::new());
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(1_700_000_000_000)));
    let router = Arc::new(HintRouter::new());
    let handle = HintHandle::new();
    router.register(&conn(), handle.clone()).unwrap();
    let shaper = Arc::new(EventShaper::new(router));

    // A hint row: no body, a hostile id and digest.
    let mut hint = delivery("shop", "digest:h1", "h1", b"", 0);
    hint.kind = DeliveryKind::Hint;
    hint.body = None;
    hint.upstream_id = Some("../../admin/evil?x=1".into());
    let row = match store.accept(hint, ctx(0, 10)).await.unwrap() {
        reyin_hooks::inbound::Accepted::New { row, .. } => row,
        _ => unreachable!(),
    };
    // A real delivery next to it still goes through.
    store
        .accept(
            delivery(
                "shop",
                "digest:s1",
                "s1",
                br#"{"id":9,"updated_at":"2023-11-14T22:00:00Z"}"#,
                1,
            ),
            ctx(1, 10),
        )
        .await
        .unwrap();
    sink.push_result(Ok(vec![Delivery::new(
        FlowId::parse("print-orders").unwrap(),
        1,
        DeliveryOutcome::Accepted,
        Timestamp::from_millis(0),
    )]));
    let h = HandOff::new(store.clone(), sink.clone(), clock).with_shaper(shaper);
    let rep = h.run_once().await.unwrap();
    assert_eq!(rep.handed_off, 2);
    // The hint marked the poller and produced no event.
    assert!(handle.is_dirty());
    let events = sink.events();
    assert_eq!(
        events.len(),
        1,
        "only the signed delivery reached the engine"
    );
    assert_eq!(events[0].payload["id"], 9);
    let r = store.get(row).await.unwrap().unwrap();
    assert_eq!(r.delivery.state, DeliveryState::HandedOff);
    assert!(r.delivery.body.is_none());
}

#[tokio::test]
async fn a_bad_mapped_payload_is_dropped_not_fed() {
    let store = Arc::new(MemoryStore::new());
    let sink = Arc::new(RecordingSink::new());
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(1_700_000_000_000)));
    let shaper = EventShaper::new(Arc::new(HintRouter::new()));
    shaper
        .bind(&conn(), FieldMap::from_preset(&shopify()), [])
        .unwrap();
    store
        .accept(
            delivery("shop", "k", "k", br#"{"unrelated": true}"#, 0),
            ctx(0, 10),
        )
        .await
        .unwrap();
    let rep = HandOff::new(store.clone(), sink.clone(), clock)
        .with_shaper(Arc::new(shaper))
        .run_once()
        .await
        .unwrap();
    assert_eq!((rep.dropped, rep.handed_off), (1, 0));
    assert!(sink.events().is_empty());
}
