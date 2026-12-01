// SPDX-FileCopyrightText: 2026 Fernando Sanjar Mazzilli
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The engine reads a strict RFC 3339 string as the event version, so a
//! flow whose `version_key` is a platform timestamp (`updated_at`) guards stale and newer
//! deliveries. A string that is not a strict RFC 3339 time is refused before any claim.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::*;
use reyin_flow::*;
use serde_json::{Value, json};

/// A webhook flow that versions on `version_key` (a `trigger.payload.*` path).
fn flow_on(version_key: &str) -> Value {
    let mut f = webhook_flow(json!([print_step("p")]));
    f["trigger"]["version_key"] = json!(version_key);
    f
}

/// A delivery of order `order` whose payload field `field` is `version` (any JSON value);
/// the host sets no version, so the engine reads the payload.
fn delivery(order: u64, field: &str, version: Value, dedupe: &str) -> TriggerEvent {
    let mut payload = json!({"id": order, "sku": "SKU-1"});
    payload[field] = version;
    TriggerEvent::new(
        EventSource::Connection(Alias::parse("shop").unwrap()),
        TriggerKind::Webhook,
        payload,
        Timestamp::from_millis(1_700_000_000_000),
    )
    .with_topic("orders/create")
    .with_dedupe_key(dedupe)
}

fn outcome(r: &Rig, ev: TriggerEvent) -> DeliveryOutcome {
    r.submit(ev)[0].outcome
}

#[test]
fn rfc3339_newer_runs_older_and_equal_are_stale() {
    let r = rig();
    r.put(&flow_on("trigger.payload.updated_at"));
    let at = |v: &str, n: u32| delivery(7, "updated_at", json!(v), &format!("id:{n}"));
    assert_eq!(
        outcome(&r, at("2023-11-14T22:13:20Z", 1)),
        DeliveryOutcome::Accepted
    );
    r.work();
    // The same instant, spelled three ways, and an older one: all Stale.
    for (n, v) in [
        "2023-11-14T22:13:20Z",
        "2023-11-15T00:13:20+02:00",
        "2023-11-14T22:13:20.9Z",
        "2023-11-14T22:13:19Z",
        "2023-11-14T22:13:20-00:00",
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(
            outcome(&r, at(v, 10 + n as u32)),
            DeliveryOutcome::Stale,
            "{v}"
        );
    }
    r.work();
    assert_eq!(r.runs().len(), 1);
    // One second newer is a real update and runs.
    assert_eq!(
        outcome(&r, at("2023-11-14T22:13:21Z", 2)),
        DeliveryOutcome::Accepted
    );
    r.work();
    assert_eq!(r.runs().len(), 2);
    assert_eq!(r.fake_print.batches(), 2);
    // The newer offset form of an older instant is still older.
    assert_eq!(
        outcome(&r, at("2023-11-15T00:13:20+02:00", 3)),
        DeliveryOutcome::Stale
    );
}

#[test]
fn rfc3339_and_integer_seconds_compare_in_one_unit() {
    // A webhook that carried integer seconds, then a poll that carries the string.
    let r = rig();
    r.put(&flow_on("trigger.payload.updated_at"));
    assert_eq!(
        outcome(
            &r,
            delivery(9, "updated_at", json!(1_700_000_000_u64), "id:a")
        ),
        DeliveryOutcome::Accepted
    );
    r.work();
    assert_eq!(
        outcome(
            &r,
            delivery(9, "updated_at", json!("2023-11-14T22:13:20Z"), "id:b")
        ),
        DeliveryOutcome::Stale
    );
    assert_eq!(
        outcome(
            &r,
            delivery(9, "updated_at", json!("2023-11-14T22:13:21Z"), "id:c")
        ),
        DeliveryOutcome::Accepted
    );
    r.work();
    // And the other way round.
    let r = rig();
    r.put(&flow_on("trigger.payload.updated_at"));
    r.submit(delivery(
        9,
        "updated_at",
        json!("2023-11-14T22:13:20Z"),
        "id:a",
    ));
    r.work();
    assert_eq!(
        outcome(
            &r,
            delivery(9, "updated_at", json!(1_700_000_000_u64), "id:b")
        ),
        DeliveryOutcome::Stale
    );
    assert_eq!(
        outcome(
            &r,
            delivery(9, "updated_at", json!(1_700_000_001_u64), "id:c")
        ),
        DeliveryOutcome::Accepted
    );
}

#[test]
fn bad_version_string_is_rejected_before_any_claim() {
    let long = format!("2023-11-14T22:13:20.{}Z", "1".repeat(20)); // 41 characters
    assert_eq!(long.len(), 41);
    let bad = [
        "not-a-date",
        "",
        "2023-11-14 22:13:20Z",
        "2023-11-14T22:13:60Z",
        "2023-11-14T22:13:20",
        "2023-11-14T22:13:20+0200",
        "1969-12-31T23:59:59Z",
        "2023-02-30T00:00:00Z",
        "2023-11-14",
        "2023-11-14T22:13:20Zjunk",
        "2023-11-14T22:13:20\u{ff}Z",
        long.as_str(),
    ];
    for (n, v) in bad.iter().enumerate() {
        let r = rig();
        r.put(&flow_on("trigger.payload.updated_at"));
        let d = r.submit(delivery(5, "updated_at", json!(v), &format!("id:{n}")));
        assert_eq!(
            d[0].outcome,
            DeliveryOutcome::Rejected(IssueCode::BadValue),
            "{v:?}"
        );
        r.work();
        assert!(r.runs().is_empty(), "{v:?}");
        // Positive control: nothing was claimed, so a valid event for the same key runs.
        assert_eq!(
            outcome(
                &r,
                delivery(5, "updated_at", json!("2023-11-14T22:13:20Z"), "id:ok")
            ),
            DeliveryOutcome::Accepted,
            "{v:?}"
        );
        r.work();
        assert_eq!(r.runs().len(), 1);
    }
}

/// The rig's clock starts at 1_700_000_000 s, which is `2023-11-14T22:13:20Z`.
#[test]
fn far_future_string_is_rejected_before_any_claim() {
    let r = rig();
    r.put(&flow_on("trigger.payload.updated_at"));
    let at = |v: &str, n: &str| delivery(4, "updated_at", json!(v), &format!("id:{n}"));
    // A signed far-future time, by `Z` and by the largest offset (the latest instant).
    for (n, v) in [
        "9999-12-31T23:59:59Z",
        "9999-12-31T23:59:59-23:59",
        "2024-11-14T22:13:20Z",
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(
            outcome(&r, at(v, &format!("f{n}"))),
            DeliveryOutcome::Rejected(IssueCode::BadValue),
            "{v}"
        );
    }
    r.work();
    assert!(r.runs().is_empty(), "nothing was claimed");
    // The order is not poisoned: a genuine update runs, and a later one after it too.
    assert_eq!(
        outcome(&r, at("2023-11-14T22:13:20Z", "a")),
        DeliveryOutcome::Accepted
    );
    r.work();
    assert_eq!(
        outcome(&r, at("2023-11-14T22:14:00Z", "b")),
        DeliveryOutcome::Accepted
    );
    r.work();
    assert_eq!(r.runs().len(), 2);
}

#[test]
fn version_within_the_ceiling_is_accepted_and_one_second_past_is_not() {
    // now = 2023-11-14T22:13:20Z; the ceiling is now + 86_400 s = 2023-11-15T22:13:20Z.
    let r = rig();
    r.put(&flow_on("trigger.payload.updated_at"));
    let at = |v: &str, n: &str| delivery(4, "updated_at", json!(v), &format!("id:{n}"));
    assert_eq!(
        outcome(&r, at("2023-11-15T22:13:21Z", "over")),
        DeliveryOutcome::Rejected(IssueCode::BadValue)
    );
    // The same instant with an offset is the same instant.
    assert_eq!(
        outcome(&r, at("2023-11-16T00:13:21+02:00", "over-offset")),
        DeliveryOutcome::Rejected(IssueCode::BadValue)
    );
    assert_eq!(
        outcome(&r, at("2023-11-15T22:13:20Z", "edge")),
        DeliveryOutcome::Accepted
    );
    r.work();
    assert_eq!(r.runs().len(), 1);
    // An integer version is the host's own counter and is not held to the clock.
    let r = rig();
    r.put(&flow_on("trigger.payload.updated_at"));
    assert_eq!(
        outcome(
            &r,
            delivery(4, "updated_at", json!(1_u64 << 50), "id:big-int")
        ),
        DeliveryOutcome::Accepted
    );
}

#[test]
fn gmt_path_reads_offsetless_as_utc() {
    let r = rig();
    r.put(&flow_on("trigger.payload.date_modified_gmt"));
    let at = |v: &str, n: u32| delivery(3, "date_modified_gmt", json!(v), &format!("id:{n}"));
    assert_eq!(
        outcome(&r, at("2023-11-14T22:13:20", 1)),
        DeliveryOutcome::Accepted
    );
    r.work();
    // Offsetless is UTC, so the same instant with `Z` or `+00:00` is Stale and a second
    // later runs.
    assert_eq!(
        outcome(&r, at("2023-11-14T22:13:20Z", 2)),
        DeliveryOutcome::Stale
    );
    assert_eq!(
        outcome(&r, at("2023-11-14T22:13:20+00:00", 3)),
        DeliveryOutcome::Stale
    );
    assert_eq!(
        outcome(&r, at("2023-11-14T22:13:20.7", 4)),
        DeliveryOutcome::Stale
    );
    assert_eq!(
        outcome(&r, at("2023-11-14T22:13:21", 5)),
        DeliveryOutcome::Accepted
    );
    // An offset on a `_gmt` field is still honoured.
    assert_eq!(
        outcome(&r, at("2023-11-15T00:13:21+02:00", 6)),
        DeliveryOutcome::Stale
    );
    assert_eq!(
        outcome(&r, at("2023-11-15T00:13:22+02:00", 7)),
        DeliveryOutcome::Accepted
    );
    r.work();
    assert_eq!(r.runs().len(), 3);
}

#[test]
fn non_gmt_path_needs_an_offset() {
    for key in ["updated_at", "date_modified", "gmt_updated_at"] {
        let r = rig();
        r.put(&flow_on(&format!("trigger.payload.{key}")));
        let d = r.submit(delivery(3, key, json!("2023-11-14T22:13:20"), "id:1"));
        assert_eq!(
            d[0].outcome,
            DeliveryOutcome::Rejected(IssueCode::BadValue),
            "{key}"
        );
        assert!(r.runs().is_empty());
    }
    // Only the last path segment counts, as the poll source reads the last pointer token.
    let r = rig();
    let mut f = flow_on("trigger.payload.meta.updated_at");
    f["trigger"]["business_key"] = json!("trigger.payload.id");
    r.put(&f);
    let mut ev = delivery(3, "id", json!(3), "id:1");
    ev.payload["meta"] = json!({"updated_at": "2023-11-14T22:13:20"});
    assert_eq!(
        outcome(&r, ev),
        DeliveryOutcome::Rejected(IssueCode::BadValue)
    );
}

#[test]
fn integer_and_host_set_versions_unchanged() {
    // A float, a negative integer, a boolean, null and a missing field give no version, as
    // before: the first delivery claims the order unversioned and a later one that carries a
    // version is Stale (never a second print).
    let cases = [
        json!(1.5),
        json!(-4),
        json!(true),
        json!(null),
        json!([1]),
        json!({"a": 1}),
    ];
    for (n, v) in cases.iter().enumerate() {
        let r = rig();
        r.put(&flow_on("trigger.payload.updated_at"));
        assert_eq!(
            outcome(
                &r,
                delivery(1, "updated_at", v.clone(), &format!("id:a{n}"))
            ),
            DeliveryOutcome::Accepted,
            "{v}"
        );
        r.work();
        assert_eq!(
            outcome(
                &r,
                delivery(1, "updated_at", json!(100), &format!("id:b{n}"))
            ),
            DeliveryOutcome::Stale,
            "{v}"
        );
        r.work();
        assert_eq!(r.runs().len(), 1, "{v}");
    }
    // A missing field is the same.
    let r = rig();
    r.put(&flow_on("trigger.payload.updated_at"));
    let mut ev = delivery(1, "x", json!(1), "id:m1");
    ev.payload.as_object_mut().unwrap().remove("x");
    assert_eq!(outcome(&r, ev), DeliveryOutcome::Accepted);
    // An integer over the safe range is no version either.
    let r = rig();
    r.put(&flow_on("trigger.payload.updated_at"));
    assert_eq!(
        outcome(&r, delivery(1, "updated_at", json!(u64::MAX), "id:big")),
        DeliveryOutcome::Accepted
    );
    // A host-set version wins: the payload string is not even read.
    let r = rig();
    r.put(&flow_on("trigger.payload.updated_at"));
    let host = |s: &str, v: u64, n: &str| {
        delivery(2, "updated_at", json!(s), n).with_business_key("2", Some(EventVersion(v)))
    };
    assert_eq!(
        outcome(&r, host("garbage", 5, "id:h1")),
        DeliveryOutcome::Accepted
    );
    r.work();
    assert_eq!(
        outcome(&r, host("2030-01-01T00:00:00Z", 5, "id:h2")),
        DeliveryOutcome::Stale
    );
    assert_eq!(
        outcome(&r, host("garbage", 6, "id:h3")),
        DeliveryOutcome::Accepted
    );
}
