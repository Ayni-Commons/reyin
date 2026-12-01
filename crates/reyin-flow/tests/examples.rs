//! FL-45: the shipped example flows run end to end on fakes against synthetic fixtures and
//! match their golden transcripts. No platform conformance is claimed, and every fixture
//! says so. FL-71: the guide carries the QR content notice.
//!
//! To refresh a golden file after a deliberate change: `REYIN_BLESS=1 cargo test -p
//! reyin-flow --test examples`, then review the diff.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::PathBuf;

use common::*;
use reyin_flow::*;
use serde_json::{Value, json};

fn path(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(rel)
}

fn read_json(rel: &str) -> Value {
    serde_json::from_slice(&std::fs::read(path(rel)).unwrap()).unwrap()
}

fn event_of(fx: &Value, kind: TriggerKind, delivery: &str) -> TriggerEvent {
    let (src, topic) = (
        fx["source"].as_str().unwrap(),
        fx["topic"].as_str().unwrap(),
    );
    TriggerEvent::new(
        EventSource::Connection(Alias::parse(src).unwrap()),
        kind,
        fx["payload"].clone(),
        Timestamp::from_millis(1_700_000_000_000),
    )
    .with_topic(topic)
    .with_dedupe_key(&format!("id:{delivery}"))
    // The host that reads the payload turns the platform's timestamp into the integer
    // version the engine compares.
    .with_business_key(
        fx["business_key"].as_str().unwrap(),
        Some(EventVersion(fx["version"].as_u64().unwrap())),
    )
}

fn bless_or_compare(rel: &str, actual: &Value) {
    if std::env::var_os("REYIN_BLESS").is_some() {
        let mut t = serde_json::to_string_pretty(actual).unwrap();
        t.push('\n');
        std::fs::write(path(rel), t).unwrap();
    }
    assert_eq!(&read_json(rel), actual, "{rel} differs from the run");
}

/// Runs an example flow on a rig over its fixture and returns the transcript.
fn transcript(flow_rel: &str, fixture_rel: &str, kind: TriggerKind) -> Value {
    let r = rig();
    let flow = read_json(flow_rel);
    let id = r.put(&flow);
    let fx = read_json(fixture_rel);
    assert_eq!(fx["synthetic"], json!(true));
    let delivery = fx["delivery_id"].as_str().unwrap();
    let d1 = r.submit(event_of(&fx, kind, delivery));
    r.work();
    let run = r.run_info(d1[0].run.as_ref().unwrap());
    assert_eq!(run.state, RunState::Succeeded, "{flow_rel}");
    // The same delivery again is a duplicate; a new delivery of the same order and version
    // is stale. Neither prints.
    let again = r.submit(event_of(&fx, kind, delivery));
    let other = r.submit(event_of(&fx, kind, "syn-other-delivery"));
    r.work();
    let outcomes: Vec<String> = [&d1[0], &again[0], &other[0]]
        .iter()
        .map(|d| format!("{:?}", d.outcome))
        .collect();
    let mut prints = r.fake_print.transcript();
    for p in &mut prints {
        let k = p["batch_key"]
            .as_str()
            .unwrap()
            .replace(run.id.as_str(), "<run>");
        p["batch_key"] = json!(k);
    }
    json!({
        "synthetic": true,
        "flow": id.as_str(),
        "run_state": format!("{:?}", run.state),
        "deliveries": outcomes,
        "print": prints,
    })
}

#[test]
fn example_shopify_paid_label() {
    let t = transcript(
        "flows/examples/shopify-paid-label.reyinflow.json",
        "flows/fixtures/shopify-order-paid.synthetic.json",
        TriggerKind::Webhook,
    );
    // Called once, with the expected values and the batch key of the run and step.
    assert_eq!(t["print"].as_array().unwrap().len(), 1);
    assert_eq!(t["print"][0]["batch_key"], json!("flow:<run>:label"));
    assert_eq!(t["print"][0]["rows"][0]["order_name"], json!("#SYN-9001"));
    assert_eq!(t["deliveries"], json!(["Accepted", "Duplicate", "Stale"]));
    bless_or_compare("flows/golden/shopify-paid-label.golden.json", &t);
}

#[test]
fn example_woocommerce_poll_batch() {
    let t = transcript(
        "flows/examples/woocommerce-item-labels.reyinflow.json",
        "flows/fixtures/woocommerce-order.synthetic.json",
        TriggerKind::Poll,
    );
    assert_eq!(t["print"].as_array().unwrap().len(), 1, "one batch");
    assert_eq!(t["print"][0]["rows"].as_array().unwrap().len(), 3);
    assert_eq!(t["print"][0]["batch_key"], json!("flow:<run>:items"));
    assert_eq!(t["deliveries"], json!(["Accepted", "Duplicate", "Stale"]));
    bless_or_compare("flows/golden/woocommerce-item-labels.golden.json", &t);
}

#[test]
fn examples_validate_and_import_inactive() {
    for f in [
        "flows/examples/shopify-paid-label.reyinflow.json",
        "flows/examples/woocommerce-item-labels.reyinflow.json",
    ] {
        let bytes = std::fs::read(path(f)).unwrap();
        let def = parse_flow(&bytes).unwrap();
        assert!(!validate(&def).iter().any(FlowIssue::is_error), "{f}");
        // A stored flow starts disabled: an example never runs until a person enables it.
        let r = rig();
        let id = def.id.clone();
        r.sim
            .run(r.flows.put_revision(def, &Actor::System))
            .unwrap();
        let st = r.sim.run(r.flows.get(&id, None)).unwrap().unwrap();
        assert!(!st.enabled, "{f}");
    }
}

#[test]
fn fixtures_marked_synthetic() {
    let dir = path("flows/fixtures");
    let mut n = 0;
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        let name = p.file_name().unwrap().to_string_lossy().to_string();
        assert!(
            name.contains(".synthetic."),
            "{name}: the file name says synthetic"
        );
        let text = std::fs::read_to_string(&p).unwrap();
        let v: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v["synthetic"], json!(true), "{name}");
        assert!(
            v["note"].as_str().unwrap().contains("no conformance"),
            "{name}"
        );
        // Only invented, non-routable values: reserved example domains and a placeholder
        // country; no address that could belong to a person.
        for bad in ["@gmail", "@yahoo", "@hotmail", "http://", "https://"] {
            assert!(!text.contains(bad), "{name}: {bad}");
        }
        n += 1;
    }
    assert_eq!(n, 2);
    for f in ["shopify-paid-label", "woocommerce-item-labels"] {
        let flow = read_json(&format!("flows/examples/{f}.reyinflow.json"));
        assert_eq!(flow["meta"]["x-example"], json!("synthetic"));
        assert_eq!(flow["meta"]["x-platform-conformance"], json!("not claimed"));
        let g = read_json(&format!("flows/golden/{f}.golden.json"));
        assert_eq!(g["synthetic"], json!(true));
    }
}

/// `docs::qr_content_notice_present_in_flow_guide` (FL-71): the flow guide states that
/// the content of QR codes and barcodes is chosen by whoever supplied the data. The marker
/// is the one the batch guide uses.
#[test]
fn qr_content_notice_present_in_flow_guide() {
    let guide = std::fs::read_to_string(path("../../docs/guides/flows.md")).unwrap();
    assert!(guide.contains("QR-CONTENT-BUYER-CHOSEN"));
    let lower = guide
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    assert!(
        lower.contains(
            "the content of qr codes and barcodes is chosen by whoever supplied the data"
        )
    );
}

/// FL-71 also names the import summary: it carries the same notice when the flow prints.
#[test]
fn qr_content_notice_in_the_import_summary_of_a_printing_flow() {
    let printing = parse_flow(
        &std::fs::read(path("flows/examples/shopify-paid-label.reyinflow.json")).unwrap(),
    )
    .unwrap();
    let s = CapabilitySummary::of(&printing);
    assert!(s.prints);
    assert_eq!(s.notices(), vec![QR_CONTENT_NOTICE]);
    assert!(QR_CONTENT_NOTICE.contains("QR-CONTENT-BUYER-CHOSEN"));
    let quiet = parse_flow(
        &serde_json::to_vec(&manual_flow(json!([{"id": "s", "kind": "set_variable",
        "params": {"name": "x", "value": "1"}}])))
        .unwrap(),
    )
    .unwrap();
    assert!(CapabilitySummary::of(&quiet).notices().is_empty());
}
