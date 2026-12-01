//! Tests of pack planning (LP1 sections 5 and 21): order, group policy, copies, limits,
//! chunks, and the secret handling of key packs.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::pin;
use std::task::{Context, Poll, Waker};

use reyin_batch::pack::{
    EntryProgress, EntryState, MemberSpec, PackPlan, PackSkipReason, PackSpec, Page, PlanState,
    PromptValue, chunk_progress, plan_pack,
};
use reyin_batch::{
    BatchConfig, BatchError, EditorTypedProof, LocalFileProof, PlanHost, PlanOrigin,
};
use reyin_data::pack::{BuiltinPacks, LabelPack, SecretText};
use reyin_data::{Budget, Format, Limits, SourceInfo, Table, TableBuilder};
use reyin_model::ids::PrinterId;
use reyin_model::label::LabelDocument;
use reyin_model::options::PrintOptions;
use reyin_model::{Error, ErrorCode};
use reyin_templates::Engine;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use time::macros::datetime;
use time_tz::{Offset, TimeZone};

fn block_on<F: Future>(f: F) -> F::Output {
    let mut f = pin!(f);
    let mut cx = Context::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(v) = f.as_mut().poll(&mut cx) {
            return v;
        }
    }
}

struct Host;
impl PlanHost for Host {
    async fn automation_safe(&self, _: &PrinterId) -> Result<bool, Error> {
        Ok(true)
    }
    async fn peek_counters(&self, _: &str) -> Result<BTreeMap<String, i64>, Error> {
        Ok(BTreeMap::new())
    }
    async fn preflight_label(
        &self,
        _: &PrinterId,
        _: &LabelDocument,
        _: &LabelDocument,
        _: &PrintOptions,
    ) -> Result<(), Error> {
        Ok(())
    }
}

fn frame() -> Value {
    json!({"x": 0, "y": 0, "w": 40000, "h": 40000})
}

fn text_el(id: &str, text: &str) -> Value {
    json!({"type": "text", "id": id, "frame": frame(), "text": text, "sizePt": 12, "weight": 400})
}

fn qr_el() -> Value {
    json!({"type": "qr", "id": "qr", "frame": frame(),
           "payload": {"format": "text", "text": "{{key_text}}"}, "ecc": "L", "minModuleUm": 400})
}

fn template(variables: Value, elements: Vec<Value>) -> LabelDocument {
    let mut base: Value = serde_json::from_str(include_str!(
        "../../reyin-templates/templates/samples/hello.json"
    ))
    .unwrap();
    base["variables"] = variables;
    base["elements"] = Value::Array(elements);
    serde_json::from_value(base).unwrap()
}

fn tvar(key: &str, required: bool) -> Value {
    json!({"key": key, "kind": {"type": "text", "maxLen": 40}, "label": key, "required": required})
}

fn table(headers: &[&str], rows: &[Vec<String>]) -> Table {
    let mut b = TableBuilder::new(SourceInfo::new(Format::Csv), Limits::default());
    b.headers(headers.iter().copied()).unwrap();
    for (i, r) in rows.iter().enumerate() {
        b.push_text_row(i as u64 + 2, r.iter().cloned()).unwrap();
    }
    b.finish()
}

fn file_table(headers: &[&str], rows: &[Vec<String>]) -> Table {
    let mut b = TableBuilder::new(SourceInfo::new(Format::Csv), Limits::default());
    b.headers(headers.iter().copied()).unwrap();
    for (i, r) in rows.iter().enumerate() {
        b.push_text_row(i as u64 + 2, r.iter().cloned()).unwrap();
    }
    let mut t = b.finish();
    t.source.byte_len = 10;
    t.source.sha256 = "ab".repeat(32);
    t
}

fn rows(v: &[&[&str]]) -> Vec<Vec<String>> {
    v.iter()
        .map(|r| r.iter().map(|s| (*s).to_owned()).collect())
        .collect()
}

// ---- the order pack -------------------------------------------------------------------

fn order_pack(order: &str, on_invalid: &str) -> LabelPack {
    let json = format!(
        r#"{{
  "format": "reyin-label-pack", "version": 1, "id": "orders", "name": "Orders",
  "created": "2026-11-17T09:00:00Z", "updated": "2026-11-17T09:00:00Z",
  "source": {{ "format": "any", "header": "present", "skipRows": 0, "ragged": "error", "hiddenRows": "keep" }},
  "data": {{ "shape": "grouped", "groupBy": [ {{ "by-header": "order_no" }} ], "order": "{order}", "onInvalid": "{on_invalid}" }},
  "members": [
    {{ "id": "ship", "title": "Shipping", "required": true, "template": {{ "id": "tpl-ship" }},
       "printerRole": "p", "repeat": "once", "copies": {{ "const": 1 }},
       "columns": [
         {{ "key": "order_no", "column": {{ "by-header": "order_no" }}, "scope": "group" }},
         {{ "key": "customer", "column": {{ "by-header": "customer" }}, "scope": "group" }} ] }},
    {{ "id": "item", "title": "Item", "required": true, "template": {{ "id": "tpl-item" }},
       "printerRole": "p", "repeat": "perLine", "copies": {{ "column": {{ "by-header": "qty" }}, "max": 50 }},
       "columns": [
         {{ "key": "order_no", "column": {{ "by-header": "order_no" }}, "scope": "group" }},
         {{ "key": "sku", "column": {{ "by-header": "sku" }}, "scope": "line" }} ] }}
  ]
}}"#
    );
    LabelPack::parse(json.as_bytes()).unwrap()
}

fn order_members() -> Vec<MemberSpec> {
    vec![
        MemberSpec::new(
            "ship",
            template(
                json!([tvar("order_no", true), tvar("customer", true)]),
                vec![text_el("t", "{{order_no}} {{customer}}")],
            ),
        ),
        MemberSpec::new(
            "item",
            template(
                json!([tvar("order_no", true), tvar("sku", true)]),
                vec![text_el("t", "{{order_no}} {{sku}}")],
            ),
        ),
    ]
}

fn printers() -> BTreeMap<String, PrinterId> {
    [
        ("p".to_owned(), PrinterId("p1".into())),
        ("card".to_owned(), PrinterId("p1".into())),
        ("small".to_owned(), PrinterId("p2".into())),
    ]
    .into_iter()
    .collect()
}

fn order_table(extra: &[&[&str]]) -> Table {
    let mut r = rows(&[
        &["A", "Ann", "s1", "2"],
        &["A", "Ann", "s2", "1"],
        &["B", "Bob", "s3", "1"],
    ]);
    r.extend(rows(extra));
    table(&["order_no", "customer", "sku", "qty"], &r)
}

fn plan_orders(pack: LabelPack, t: Table) -> Result<PackPlan, BatchError> {
    let spec = PackSpec::new(pack, order_members(), printers(), t);
    block_on(plan_pack(
        &Host,
        &Engine::new(),
        spec,
        &BatchConfig::default(),
        PlanOrigin::unattended(),
        &Budget::default(),
    ))
}

fn all(plan: &PackPlan) -> Vec<reyin_batch::pack::EntryInfo> {
    plan.entries(Page::new(0, 1000))
}

fn label(e: &reyin_batch::pack::EntryInfo) -> String {
    format!("{}#{}", e.member_id, e.group_no)
}

#[test]
fn order_member_major_and_group_major() {
    let plan = plan_orders(order_pack("member", "skipGroup"), order_table(&[])).unwrap();
    let got: Vec<String> = all(&plan).iter().map(label).collect();
    assert_eq!(got, ["ship#1", "ship#2", "item#1", "item#1", "item#2"]);
    let nos: Vec<u32> = all(&plan).iter().map(|e| e.entry_no).collect();
    assert_eq!(nos, [1, 2, 3, 4, 5]);
    let p = plan.preview();
    assert_eq!((p.entries, p.ready, p.prints), (5, 5, 6));
    // Two templates: two chunks; copies from data: 2 + 1 + 1 labels in the item chunk.
    assert_eq!(plan.chunks().len(), 2);
    assert_eq!(plan.chunks()[1].chunk().labels, 4);
    assert_eq!(plan.chunks()[1].chunk().row_copies, [2, 1, 1]);

    let plan = plan_orders(order_pack("group", "skipGroup"), order_table(&[])).unwrap();
    let got: Vec<String> = all(&plan).iter().map(label).collect();
    assert_eq!(got, ["ship#1", "item#1", "item#1", "ship#2", "item#2"]);
    assert_eq!(plan.chunks().len(), 4);
}

/// The `yyyy-MM-dd HH:mm` text `at` has in the zone the pack preview uses.
fn local_text(at: time::OffsetDateTime) -> String {
    let zone = reyin_templates::local_timezone();
    let local = at.to_offset(zone.get_offset_utc(&at).to_utc());
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        local.year(),
        u8::from(local.month()),
        local.day(),
        local.hour(),
        local.minute()
    )
}

/// An instant at local midnight where the local and UTC dates differ, when the host has one.
fn near_local_midnight() -> time::OffsetDateTime {
    let zone = reyin_templates::local_timezone();
    for target in [
        datetime!(2024-12-31 23:30:00 UTC),
        datetime!(2024-12-31 00:30:00 UTC),
    ] {
        let offset = zone.get_offset_utc(&target).to_utc();
        let instant = target - time::Duration::seconds(i64::from(offset.whole_seconds()));
        if instant.to_offset(offset).date() != instant.date() {
            return instant;
        }
    }
    datetime!(2024-12-31 23:59:58 UTC)
}

fn dated_members() -> Vec<MemberSpec> {
    let date_el = json!({"type": "date", "id": "when", "frame": frame(),
                         "format": "yyyy-MM-dd HH:mm"});
    vec![
        MemberSpec::new(
            "ship",
            template(
                json!([tvar("order_no", true), tvar("customer", true)]),
                vec![date_el, text_el("t", "{{order_no}} {{customer}}")],
            ),
        ),
        MemberSpec::new(
            "item",
            template(
                json!([tvar("order_no", true), tvar("sku", true)]),
                vec![text_el("t", "{{order_no}} {{sku}}")],
            ),
        ),
    ]
}

#[test]
fn pack_sample_date_uses_the_print_zone() {
    let now = near_local_midnight();
    let mut spec = PackSpec::new(
        order_pack("member", "skipGroup"),
        dated_members(),
        printers(),
        order_table(&[]),
    );
    spec.render_time = Some(now);
    let plan = block_on(plan_pack(
        &Host,
        &Engine::new(),
        spec,
        &BatchConfig::default(),
        PlanOrigin::unattended(),
        &Budget::default(),
    ))
    .unwrap();
    let ship = plan
        .preview()
        .members
        .iter()
        .find(|m| m.member_id == "ship")
        .expect("ship member");
    let text = &ship.sample[0]
        .texts
        .iter()
        .find(|t| t.element_id == "when")
        .expect("date text")
        .text;
    assert_eq!(text, &local_text(now));
}

#[test]
fn plan_is_pure_and_deterministic() {
    let t = datetime!(2026-11-18 10:00 UTC);
    let mk = || {
        let mut spec = PackSpec::new(
            order_pack("member", "skipGroup"),
            order_members(),
            printers(),
            order_table(&[]),
        );
        spec.render_time = Some(t);
        block_on(plan_pack(
            &Host,
            &Engine::new(),
            spec,
            &BatchConfig::default(),
            PlanOrigin::unattended(),
            &Budget::default(),
        ))
        .unwrap()
    };
    let (a, b) = (mk(), mk());
    assert_eq!(a.digest(), b.digest());
    assert_eq!(a.render_time(), t);
    assert_eq!(a.preview().render_time, t);
}

#[test]
fn skip_group_blocks_siblings_and_skip_entry_prints_valid() {
    // The line with an empty sku is invalid (a required value).
    let bad = order_table(&[&["B", "Bob", "", "1"]]);
    let plan = plan_orders(order_pack("member", "skipGroup"), bad).unwrap();
    let by: Vec<(String, bool, bool)> = all(&plan)
        .iter()
        .map(|e| {
            (
                label(e),
                matches!(e.state, EntryState::Skipped(PackSkipReason::GroupBlocked)),
                matches!(e.state, EntryState::Invalid(_)),
            )
        })
        .collect();
    // Group 2 (order B): its shipping label and its valid item are blocked.
    assert!(by.contains(&("ship#2".into(), true, false)));
    assert_eq!(by.iter().filter(|x| x.2).count(), 1);
    assert_eq!(plan.preview().ready, 3);
    assert_eq!(plan.preview().skipped, 2);

    let bad = order_table(&[&["B", "Bob", "", "1"]]);
    let plan = plan_orders(order_pack("member", "skipEntry"), bad).unwrap();
    assert_eq!(plan.preview().ready, 5);
    assert_eq!(plan.preview().invalid, 1);
    assert_eq!(plan.preview().skipped, 0);
}

#[test]
fn copies_zero_skips_and_bad_copies_are_invalid() {
    let t = table(
        &["order_no", "customer", "sku", "qty"],
        &rows(&[
            &["A", "Ann", "s1", "0"],
            &["B", "Bob", "s2", "x"],
            &["C", "Cy", "s3", "51"],
        ]),
    );
    let plan = plan_orders(order_pack("member", "skipEntry"), t).unwrap();
    let items: Vec<_> = all(&plan)
        .into_iter()
        .filter(|e| e.member_id == "item")
        .collect();
    assert!(matches!(
        items[0].state,
        EntryState::Skipped(PackSkipReason::CopiesZero)
    ));
    for e in &items[1..] {
        let EntryState::Invalid(i) = &e.state else {
            panic!("{e:?}")
        };
        assert_eq!(i.code, "pack-copies-invalid");
    }
}

#[test]
fn hostile_values_make_one_label_per_entry_and_never_truncate() {
    let t = table(
        &["order_no", "customer", "sku", "qty"],
        &rows(&[
            &["A", "^XA~DG\u{1b}", "s1", "1"],
            &["B", "a\0b", "s1", "1"],
            &["C", &"x".repeat(5000), "s1", "1"],
        ]),
    );
    let plan = plan_orders(order_pack("member", "skipEntry"), t).unwrap();
    let ships: Vec<_> = all(&plan)
        .into_iter()
        .filter(|e| e.member_id == "ship")
        .collect();
    // ESC is a control character, NUL too, 5000 characters exceed the variable's maximum.
    assert!(
        ships
            .iter()
            .all(|e| matches!(e.state, EntryState::Invalid(_)))
    );
    let t = table(
        &["order_no", "customer", "sku", "qty"],
        &rows(&[&["A", "^XA~DG", "s1", "1"]]),
    );
    let plan = plan_orders(order_pack("member", "skipEntry"), t).unwrap();
    assert_eq!(plan.preview().ready, 2);
    assert_eq!(plan.preview().prints, 2);
}

#[test]
fn limits_are_enforced_once() {
    // 10,001 selected rows.
    let many: Vec<Vec<String>> = (0..10_001)
        .map(|i| vec![format!("o{i}"), "c".into(), "s".into(), "1".into()])
        .collect();
    let t = table(&["order_no", "customer", "sku", "qty"], &many);
    let Err(BatchError::TooLarge { what, .. }) = plan_orders(order_pack("member", "skipGroup"), t)
    else {
        panic!()
    };
    assert_eq!(what, "rows");
    // 101 lines of 1000 copies: more than 100,000 prints.
    let lines: Vec<Vec<String>> = (0..101)
        .map(|i| vec!["A".into(), "c".into(), format!("s{i}"), "50".into()])
        .collect();
    let mut p = order_pack("member", "skipGroup");
    p.members[1].copies = reyin_data::pack::CopiesRule::Const(1000);
    let t = table(&["order_no", "customer", "sku", "qty"], &lines);
    let Err(BatchError::TooLarge { what, .. }) = plan_orders(p, t) else {
        panic!()
    };
    assert_eq!(what, "prints");
}

#[test]
fn unbound_member_or_role_is_refused() {
    let mut spec = PackSpec::new(
        order_pack("member", "skipGroup"),
        order_members(),
        BTreeMap::new(),
        order_table(&[]),
    );
    let r = block_on(plan_pack(
        &Host,
        &Engine::new(),
        std::mem::replace(
            &mut spec,
            PackSpec::new(
                order_pack("member", "skipGroup"),
                order_members(),
                printers(),
                order_table(&[]),
            ),
        ),
        &BatchConfig::default(),
        PlanOrigin::unattended(),
        &Budget::default(),
    ));
    assert!(matches!(
        r,
        Err(BatchError::PackUnbound {
            what: "printer",
            ..
        })
    ));
    spec.members.pop();
    let r = block_on(plan_pack(
        &Host,
        &Engine::new(),
        spec,
        &BatchConfig::default(),
        PlanOrigin::unattended(),
        &Budget::default(),
    ));
    assert!(matches!(
        r,
        Err(BatchError::PackUnbound {
            what: "template",
            ..
        })
    ));
}

#[test]
fn chunk_progress_uses_prefix_sums_of_copies() {
    let plan = plan_orders(order_pack("member", "skipGroup"), order_table(&[])).unwrap();
    let c = plan.chunks()[1].chunk();
    // Copies 2, 1, 1.
    use EntryProgress::*;
    assert_eq!(chunk_progress(c, 0), [Queued, Queued, Queued]);
    assert_eq!(chunk_progress(c, 1), [Printing, Queued, Queued]);
    assert_eq!(chunk_progress(c, 2), [Printed, Queued, Queued]);
    assert_eq!(chunk_progress(c, 3), [Printed, Printed, Queued]);
    assert_eq!(chunk_progress(c, 4), [Printed, Printed, Printed]);
}

// ---- key packs ------------------------------------------------------------------------

const CANARY: &str = "CANARY-7f3a91c04b2e58d6-not-a-real-key";

fn key_members(multiline: bool) -> Vec<MemberSpec> {
    let name = tvar("key_name", true);
    let ty = tvar("key_type", false);
    let fp = tvar("fingerprint", false);
    let secret = json!({"key": "key_text", "kind": {"type": "secret", "multiline": multiline},
                        "label": "key", "required": true});
    let plain =
        json!({"key": "key_text", "kind": {"type": "text"}, "label": "k", "required": true});
    vec![
        MemberSpec::new(
            "private",
            template(
                json!([name, ty, fp, secret]),
                vec![
                    text_el("name", "{{key_name}}"),
                    text_el("body", "{{key_text}}"),
                    qr_el(),
                ],
            ),
        ),
        MemberSpec::new(
            "public",
            template(
                json!([name, ty, fp, plain]),
                vec![
                    text_el("name", "{{key_name}}"),
                    text_el("body", "{{key_text}}"),
                ],
            ),
        ),
        MemberSpec::new(
            "fingerprint",
            template(
                json!([name, fp]),
                vec![
                    text_el("name", "{{key_name}}"),
                    text_el("fp", "{{fingerprint}}"),
                ],
            ),
        ),
    ]
}

fn entered(fp: &str, public: &str) -> Table {
    Table::from_entered(
        ["key_name", "key_type", "public_key", "fingerprint"],
        [["ci-signing", "Ed25519", public, fp]],
    )
    .unwrap()
}

const PUB: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIEXAMPLEONLY ci@example";

fn plan_keys(
    members: Vec<MemberSpec>,
    t: Table,
    origin: PlanOrigin,
    mutate: impl FnOnce(&mut PackSpec),
    secret: Option<SecretText>,
) -> Result<PackPlan, BatchError> {
    plan_keys_on(&Host, members, t, origin, mutate, secret)
}

fn plan_keys_on<H: PlanHost>(
    host: &H,
    members: Vec<MemberSpec>,
    t: Table,
    origin: PlanOrigin,
    mutate: impl FnOnce(&mut PackSpec),
    secret: Option<SecretText>,
) -> Result<PackPlan, BatchError> {
    let pack = BuiltinPacks::get("builtin-key-backup-set").unwrap().clone();
    let mut spec = PackSpec::new(pack, members, printers(), t);
    spec.untrusted_values = false;
    if let Some(s) = secret {
        spec.secrets
            .push(PromptValue::new("private", "key_text", s));
    }
    mutate(&mut spec);
    block_on(plan_pack(
        host,
        &Engine::new(),
        spec,
        &BatchConfig::default(),
        origin,
        &Budget::default(),
    ))
}

fn typed() -> PlanOrigin {
    PlanOrigin::editor_typed(EditorTypedProof::for_tests())
}

fn openssh_key() -> String {
    let mut s = String::from("-----BEGIN OPENSSH PRIVATE KEY-----\n");
    for i in 0..6 {
        s.push_str(&format!("{CANARY}{i:04}{}\n", "A".repeat(50)));
    }
    s.push_str("-----END OPENSSH PRIVATE KEY-----\n");
    s
}

fn needles() -> Vec<String> {
    let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
    let mut out = vec![CANARY[..12].to_owned()];
    let sha = Sha256::digest(CANARY.as_bytes());
    out.push(hex(&sha));
    out.push(hex(&sha).to_uppercase());
    out.push(hex(&sha[..8]));
    // The digest of the record the way a careless plan would hash it.
    let rec = json!({"key_text": format!("{CANARY}\n")});
    let careless = Sha256::digest(serde_json::to_vec(&rec).unwrap());
    out.push(hex(&careless));
    out
}

fn leaks(hay: &str) -> bool {
    needles().iter().any(|n| hay.contains(n.as_str()))
}

#[test]
fn secret_plan_awaiting_then_supplied_with_canary_scan() {
    // Positive controls: the scan sees the canary and a derived hash.
    assert!(leaks(&format!("x {CANARY} y")));
    assert!(leaks(needles()[4].as_str()));

    let t = entered("SHA256:abc", PUB);
    let mut plan = plan_keys(key_members(true), t, typed(), |_| {}, None).unwrap();
    assert!(matches!(plan.state(), PlanState::AwaitingSecret { .. }));
    assert!(matches!(
        plan.ensure_startable(),
        Err(BatchError::PackNeedsSecret)
    ));
    assert_eq!(plan.preview().entries, 3);
    assert!(plan.contains_secrets());
    let digest_before = plan.digest().to_owned();
    assert!(plan.secret_mac().unwrap().is_none());

    block_on(plan.supply_secret(
        &Host,
        &Engine::new(),
        "private",
        "key_text",
        SecretText::from_prompt(&openssh_key(), true).unwrap(),
        &Budget::default(),
    ))
    .unwrap();
    assert!(matches!(plan.state(), PlanState::Ready));
    assert!(plan.ensure_startable().is_ok());
    // The digest covers the placeholder only: supplying a value does not change it.
    assert_eq!(plan.digest(), digest_before);
    // LP-K1: three entries, three chunks, only the private chunk holds a secret.
    assert_eq!(plan.preview().ready, 3);
    assert_eq!(plan.chunks().len(), 3);
    let secret_chunks: Vec<bool> = plan.chunks().iter().map(|c| c.contains_secrets()).collect();
    assert_eq!(secret_chunks, [true, false, false]);

    let mut everything = format!("{plan:?}{:?}{:?}", plan.preview(), all(&plan));
    everything.push_str(plan.digest());
    everything.push_str(&format!("{:?}", plan.secret_mac().unwrap()));
    for s in &plan.preview().members {
        everything.push_str(&format!("{s:?}"));
    }
    assert!(!leaks(&everything), "{everything}");
    // The preview shows the withheld secret.
    let private = &plan.preview().members[0];
    let texts = &private.sample[0].texts;
    assert!(texts.iter().any(|t| t.element_id == "body" && t.masked));
    assert!(texts.iter().all(|t| !t.text.contains("CANARY")));
    // The public key member is not masked.
    assert!(
        plan.preview().members[1].sample[0]
            .texts
            .iter()
            .any(|t| !t.masked)
    );
}

#[test]
fn secret_mac_detects_another_secret_under_the_same_plan() {
    let mk = |k: &str| {
        let mut p = plan_keys(
            key_members(true),
            entered("SHA256:abc", PUB),
            typed(),
            |_| {},
            Some(SecretText::from_prompt(k, true).unwrap()),
        )
        .unwrap();
        let _ = &mut p;
        p
    };
    let (a, b, c) = (mk("one-key"), mk("one-key"), mk("two-key"));
    assert_eq!(a.digest(), c.digest());
    let (ma, mb, mc) = (
        a.secret_mac().unwrap().unwrap(),
        b.secret_mac().unwrap().unwrap(),
        c.secret_mac().unwrap().unwrap(),
    );
    assert!(ma.matches(&mb));
    assert!(!ma.matches(&mc));
    assert_eq!(format!("{ma:?}"), "SecretMac([redacted])");
}

#[test]
fn secret_untrusted_refused_and_metadata_checked() {
    let s = || Some(SecretText::from_prompt("a-key-value", true).unwrap());
    let r = plan_keys(
        key_members(true),
        entered("SHA256:abc", PUB),
        PlanOrigin::unattended(),
        |_| {},
        s(),
    );
    assert!(matches!(r, Err(BatchError::PackSecretUntrusted)));
    // The flag can strengthen the gate on a typed origin.
    let r = plan_keys(
        key_members(true),
        entered("SHA256:abc", PUB),
        typed(),
        |sp| sp.untrusted_values = true,
        s(),
    );
    assert!(matches!(r, Err(BatchError::PackSecretUntrusted)));
    let r = plan_keys(
        key_members(true),
        entered("SHA256:abc", PUB),
        typed(),
        |sp| sp.title = "backup a-key-value".into(),
        s(),
    );
    let Err(e) = r else { panic!() };
    assert!(matches!(e, BatchError::PackSecretInMetadata));
    assert!(!e.to_string().contains("a-key-value"));
    let r = plan_keys(
        key_members(true),
        entered("SHA256:abc", PUB),
        typed(),
        |sp| sp.idempotency_key = Some("k-a-key-value".into()),
        s(),
    );
    assert!(matches!(r, Err(BatchError::PackSecretInMetadata)));
}

#[test]
fn multiline_only_when_declared_and_crlf_is_normalised() {
    // A value with line feeds for a single-line Secret is invalid.
    let key = SecretText::from_prompt("a\nb", true).unwrap();
    let plan = plan_keys(
        key_members(false),
        entered("SHA256:abc", PUB),
        typed(),
        |_| {},
        Some(key),
    )
    .unwrap();
    let e = &all(&plan)[0];
    let EntryState::Invalid(i) = &e.state else {
        panic!("{e:?}")
    };
    assert_eq!(i.code, "pack-secret-invalid");
    // CRLF paste with no final line feed: normalised, one final LF, round trip passes.
    let crlf = openssh_key().replace('\n', "\r\n");
    let crlf = crlf.trim_end().to_owned();
    let key = SecretText::from_prompt(&crlf, true).unwrap();
    assert!(key.ct_eq(&openssh_key()));
    let plan = plan_keys(
        key_members(true),
        entered("SHA256:abc", PUB),
        typed(),
        |_| {},
        Some(key),
    )
    .unwrap();
    assert_eq!(
        plan.preview().ready,
        3,
        "{:?}",
        plan.preview().invalid_entries
    );
}

#[test]
fn key_vectors_openssh_pem_near_capacity_and_too_long() {
    // About 400 characters in several lines: ready.
    let ed = format!(
        "-----BEGIN OPENSSH PRIVATE KEY-----\n{}\n-----END OPENSSH PRIVATE KEY-----\n",
        "B".repeat(340)
    );
    let plan = plan_keys(
        key_members(true),
        entered("SHA256:abc", PUB),
        typed(),
        |_| {},
        Some(SecretText::from_prompt(&ed, true).unwrap()),
    )
    .unwrap();
    assert_eq!(plan.preview().ready, 3);
    // A PEM RSA 2048 key (about 1,700 characters): fits.
    let pem = |n: usize| {
        let mut s = String::from("-----BEGIN RSA PRIVATE KEY-----\n");
        let mut left = n;
        while left > 0 {
            let k = left.min(64);
            s.push_str(&"C".repeat(k));
            s.push('\n');
            left -= k;
        }
        s.push_str("-----END RSA PRIVATE KEY-----\n");
        s
    };
    let plan = plan_keys(
        key_members(true),
        entered("SHA256:abc", PUB),
        typed(),
        |_| {},
        Some(SecretText::from_prompt(&pem(1700), true).unwrap()),
    )
    .unwrap();
    assert_eq!(plan.preview().ready, 3);
    // Near capacity (2,800 characters at level L): fits.
    let plan = plan_keys(
        key_members(true),
        entered("SHA256:abc", PUB),
        typed(),
        |_| {},
        Some(SecretText::from_prompt(&pem(2750), true).unwrap()),
    )
    .unwrap();
    assert_eq!(
        plan.preview().ready,
        3,
        "{:?}",
        plan.preview().invalid_entries
    );
    // RSA 4096 (about 3,200 characters): too long, nothing truncated.
    let plan = plan_keys(
        key_members(true),
        entered("SHA256:abc", PUB),
        typed(),
        |_| {},
        Some(SecretText::from_prompt(&pem(3200), true).unwrap()),
    )
    .unwrap();
    let EntryState::Invalid(i) = &all(&plan)[0].state else {
        panic!()
    };
    assert_eq!(i.code, "pack-secret-too-long");
    // skipGroup: the other two entries of the record group are blocked; none is ready.
    assert_eq!(plan.preview().ready, 0);
    assert!(plan.chunks().is_empty());
}

#[test]
fn secret_roundtrip_mismatch_invalid() {
    let plan = plan_keys(
        key_members(true),
        entered("SHA256:abc", PUB),
        typed(),
        |sp| {
            *sp = std::mem::replace(
                sp,
                PackSpec::new(
                    BuiltinPacks::get("builtin-key-backup-set").unwrap().clone(),
                    Vec::new(),
                    BTreeMap::new(),
                    entered("x", "y"),
                ),
            )
            .with_roundtrip_fault_for_tests();
        },
        Some(SecretText::from_prompt("short-key-text", true).unwrap()),
    )
    .unwrap();
    let EntryState::Invalid(i) = &all(&plan)[0].state else {
        panic!()
    };
    assert_eq!(i.code, "pack-secret-roundtrip");
    assert!(!format!("{i:?}").contains("short-key-text"));
    assert_eq!(plan.preview().ready, 0);
}

/// A host whose preflight finds the symbol unreadable (text over the QR code).
struct SymbolUnreadable;
impl PlanHost for SymbolUnreadable {
    async fn automation_safe(&self, _: &PrinterId) -> Result<bool, Error> {
        Ok(true)
    }
    async fn peek_counters(&self, _: &str) -> Result<BTreeMap<String, i64>, Error> {
        Ok(BTreeMap::new())
    }
    async fn preflight_label(
        &self,
        _: &PrinterId,
        _: &LabelDocument,
        _: &LabelDocument,
        _: &PrintOptions,
    ) -> Result<(), Error> {
        Err(Error::new(ErrorCode::EQrVerifyFailed, "symbol unreadable"))
    }
}

/// A secret entry whose symbol does not decode is refused with the round-trip
/// slug (no oracle on why), never the plain QR issue, and the value is not in the issue.
#[test]
fn secret_entry_with_an_unreadable_symbol_gets_the_roundtrip_slug() {
    let plan = plan_keys_on(
        &SymbolUnreadable,
        key_members(true),
        entered("SHA256:abc", PUB),
        typed(),
        |_| {},
        Some(SecretText::from_prompt("short-key-text", true).unwrap()),
    )
    .unwrap();
    let EntryState::Invalid(i) = &all(&plan)[0].state else {
        panic!()
    };
    assert_eq!(i.code, "pack-secret-roundtrip");
    assert!(!format!("{i:?}").contains("short-key-text"));
    assert_eq!(plan.preview().ready, 0);
}

#[test]
fn raw_element_with_a_secret_member_is_refused() {
    let mut members = key_members(true);
    members[0].template.elements.push(
        serde_json::from_value(
            json!({"type": "raw-passthrough", "id": "r", "frame": frame(),
            "language": "zpl", "data": "^XA^XZ"}),
        )
        .unwrap(),
    );
    let plan = plan_keys(
        members,
        entered("SHA256:abc", PUB),
        typed(),
        |_| {},
        Some(SecretText::from_prompt("short-key-text", true).unwrap()),
    )
    .unwrap();
    // The plan-time raw-element gate (BAT-74) holds for a typed plan too, so the plan is blocked
    // before any entry is built; the per-entry refusal `pack-secret-raw-refused` is the second line.
    assert!(!plan.preview().startable);
    assert!(
        plan.preview()
            .blocking
            .iter()
            .any(|b| b.slug == "raw_element_in_untrusted_batch")
    );
    assert!(all(&plan).is_empty());
}

#[test]
fn private_key_in_public_field_refused() {
    // Entry form: the private key pasted into the public key field.
    let plan = plan_keys(
        key_members(true),
        entered("SHA256:abc", "-----BEGIN OPENSSH PRIVATE KEY-----\nabc"),
        typed(),
        |_| {},
        Some(SecretText::from_prompt("short-key-text", true).unwrap()),
    )
    .unwrap();
    let bad: Vec<_> = all(&plan)
        .into_iter()
        .filter(|e| matches!(&e.state, EntryState::Invalid(i) if i.code == "pack-private-key-in-public-field"))
        .collect();
    assert_eq!(bad.len(), 1);
    assert_eq!(bad[0].member_id, "public");
    let EntryState::Invalid(i) = &bad[0].state else {
        panic!()
    };
    assert!(!i.message.contains("BEGIN"));
    assert_eq!(plan.preview().ready, 0);
    // A list file column (a local file, no secret): refused the same way, and a long
    // public key only warns.
    // A column of a data file, in any pack: refused the same way.
    let t = table(
        &["order_no", "customer", "sku", "qty"],
        &rows(&[&["A", "AGE-SECRET-KEY-1QQQQQQQ", "s1", "1"]]),
    );
    let plan = plan_orders(order_pack("member", "skipEntry"), t).unwrap();
    let invalid: Vec<_> = plan
        .preview()
        .invalid_entries
        .iter()
        .map(|i| i.issue.code.as_str())
        .collect();
    assert_eq!(invalid, ["pack-private-key-in-public-field"]);
    let long_public = format!("ssh-rsa {}", "A".repeat(300));
    let plan = plan_keys(
        key_members(true),
        entered("SHA256:abc", &long_public),
        typed(),
        |_| {},
        Some(SecretText::from_prompt("short-key-text", true).unwrap()),
    )
    .unwrap();
    assert_eq!(plan.preview().ready, 3);
    assert!(
        plan.preview()
            .notices
            .iter()
            .any(|n| n.slug == "pack-key-like-value")
    );
}

#[test]
fn local_file_origin_needs_provenance_and_typed_origin_none() {
    let r = plan_keys(
        key_members(true),
        entered("SHA256:abc", PUB),
        PlanOrigin::local_file(LocalFileProof::for_tests()),
        |_| {},
        Some(SecretText::from_prompt("k", true).unwrap()),
    );
    assert!(matches!(
        r,
        Err(BatchError::InvalidSpec { field: "origin" })
    ));
    let r = plan_keys(
        key_members(true),
        file_table(
            &["key_name", "key_type", "public_key", "fingerprint"],
            &rows(&[&["n", "t", PUB, "fp"]]),
        ),
        typed(),
        |_| {},
        None,
    );
    assert!(matches!(
        r,
        Err(BatchError::InvalidSpec { field: "origin" })
    ));
}

#[test]
fn missing_fingerprint_skips_the_group() {
    // LP-K2 with a required fingerprint in the fingerprint template.
    let mut members = key_members(true);
    members[2].template.variables[1].required = true;
    let plan = plan_keys(
        members,
        entered("", PUB),
        typed(),
        |_| {},
        Some(SecretText::from_prompt("short-key-text", true).unwrap()),
    )
    .unwrap();
    let p = plan.preview();
    assert_eq!((p.ready, p.invalid, p.skipped), (0, 1, 2));
    assert!(plan.chunks().is_empty());
}

// ---- cancel safety of supply_secret (M1) ---------------------------------------------

/// A host whose preflight can fail once, or wait once before answering.
#[derive(Default)]
struct Flaky {
    fail: std::sync::atomic::AtomicBool,
    pend: std::sync::atomic::AtomicBool,
}

struct YieldOnce(bool);
impl Future for YieldOnce {
    type Output = ();
    fn poll(mut self: std::pin::Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.0 {
            return Poll::Ready(());
        }
        self.0 = true;
        cx.waker().wake_by_ref();
        Poll::Pending
    }
}

impl PlanHost for Flaky {
    async fn automation_safe(&self, _: &PrinterId) -> Result<bool, Error> {
        Ok(true)
    }
    async fn peek_counters(&self, _: &str) -> Result<BTreeMap<String, i64>, Error> {
        Ok(BTreeMap::new())
    }
    async fn preflight_label(
        &self,
        _: &PrinterId,
        _: &LabelDocument,
        _: &LabelDocument,
        _: &PrintOptions,
    ) -> Result<(), Error> {
        use std::sync::atomic::Ordering::SeqCst;
        if self.pend.load(SeqCst) {
            YieldOnce(false).await;
        }
        if self.fail.swap(false, SeqCst) {
            return Err(Error::new(ErrorCode::EPrinterNotFound, "gone"));
        }
        Ok(())
    }
}

fn ready_plan() -> PackPlan {
    plan_keys(
        key_members(true),
        entered("SHA256:abc", PUB),
        typed(),
        |_| {},
        Some(SecretText::from_prompt("first-key-text", true).unwrap()),
    )
    .unwrap()
}

fn snapshot(p: &PackPlan) -> (String, usize, u32, usize, Vec<usize>, Vec<u8>) {
    (
        p.digest().to_owned(),
        p.chunks().len(),
        p.preview().ready,
        all(p).len(),
        p.chunks().iter().map(|c| c.chunk().record_bytes).collect(),
        p.secret_mac()
            .unwrap()
            .map(|m| format!("{m:?}"))
            .unwrap_or_default()
            .into_bytes(),
    )
}

#[test]
fn supply_secret_with_a_host_error_changes_nothing() {
    let mut plan = ready_plan();
    let before = snapshot(&plan);
    let mac_before = plan.secret_mac().unwrap().unwrap();
    let host = Flaky::default();
    host.fail.store(true, std::sync::atomic::Ordering::SeqCst);
    let r = block_on(plan.supply_secret(
        &host,
        &Engine::new(),
        "private",
        "key_text",
        SecretText::from_prompt("second-key-text", true).unwrap(),
        &Budget::default(),
    ));
    assert!(matches!(r, Err(BatchError::Core(_))));
    assert!(matches!(plan.state(), PlanState::Ready));
    assert_eq!(snapshot(&plan), before);
    // The stored secret is still the first one.
    assert!(plan.secret_mac().unwrap().unwrap().matches(&mac_before));
    // The records are intact: the entries still print their own text.
    assert!(plan.preview().ready == 3);
    // A second supply succeeds and replaces the value.
    block_on(plan.supply_secret(
        &host,
        &Engine::new(),
        "private",
        "key_text",
        SecretText::from_prompt("second-key-text", true).unwrap(),
        &Budget::default(),
    ))
    .unwrap();
    assert_eq!(plan.preview().ready, 3);
    assert!(!plan.secret_mac().unwrap().unwrap().matches(&mac_before));
}

#[test]
fn a_dropped_supply_secret_future_changes_nothing() {
    let mut plan = ready_plan();
    let before = snapshot(&plan);
    let mac_before = plan.secret_mac().unwrap().unwrap();
    let host = Flaky::default();
    host.pend.store(true, std::sync::atomic::Ordering::SeqCst);
    let engine = Engine::new();
    let budget = Budget::default();
    {
        let fut = plan.supply_secret(
            &host,
            &engine,
            "private",
            "key_text",
            SecretText::from_prompt("second-key-text", true).unwrap(),
            &budget,
        );
        let mut fut = pin!(fut);
        let mut cx = Context::from_waker(Waker::noop());
        // It reaches the preflight await and waits there; then it is dropped.
        assert!(fut.as_mut().poll(&mut cx).is_pending());
    }
    assert!(matches!(plan.state(), PlanState::Ready));
    assert_eq!(snapshot(&plan), before);
    assert!(plan.secret_mac().unwrap().unwrap().matches(&mac_before));
}

#[test]
fn oversized_secret_title_and_key_are_refused() {
    let big = SecretText::new("x".repeat(20_000));
    let r = plan_keys(
        key_members(true),
        entered("f", PUB),
        typed(),
        |_| {},
        Some(big),
    );
    assert!(matches!(
        r,
        Err(BatchError::TooLarge { what: "secret", .. })
    ));
    let r = plan_keys(
        key_members(true),
        entered("f", PUB),
        typed(),
        |sp| sp.title = "t".repeat(2000),
        None,
    );
    assert!(matches!(r, Err(BatchError::TooLarge { what: "title", .. })));
    let r = plan_keys(
        key_members(true),
        entered("f", PUB),
        typed(),
        |sp| sp.idempotency_key = Some("k".repeat(300)),
        None,
    );
    assert!(matches!(
        r,
        Err(BatchError::TooLarge {
            what: "idempotency-key",
            ..
        })
    ));
}

// ---- secret in a data column (LP-829) and the derived-secret refusals (M3) --------------

fn column_pack(extra_member: &str, include: &str, copies: &str, group_by: &str) -> LabelPack {
    let shape = if group_by.is_empty() {
        "rows"
    } else {
        "grouped"
    };
    let gb = if group_by.is_empty() {
        String::new()
    } else {
        format!(r#""groupBy": [ {{ "by-header": "{group_by}" }} ],"#)
    };
    let repeat = if group_by.is_empty() {
        "perRow"
    } else {
        "perLine"
    };
    let json = format!(
        r#"{{
  "format": "reyin-label-pack", "version": 1, "id": "cols", "name": "Cols",
  "created": "2026-11-17T09:00:00Z", "updated": "2026-11-17T09:00:00Z",
  "source": {{ "format": "any", "header": "present", "skipRows": 0, "ragged": "error", "hiddenRows": "keep" }},
  "data": {{ "shape": "{shape}", {gb} "order": "member", "onInvalid": "skipEntry" }},
  "members": [
    {{ "id": "card", "title": "Card", "required": true, "template": {{ "id": "tpl-card" }},
       "printerRole": "p", "repeat": "{repeat}", {include} "copies": {copies},
       "columns": [
         {{ "key": "name", "column": {{ "by-header": "name" }} }},
         {{ "key": "pw", "column": {{ "by-header": "pw" }} }} ] }}{extra_member}
  ]
}}"#
    );
    LabelPack::parse(json.as_bytes()).unwrap()
}

const PLAIN_MEMBER: &str = r#",
    { "id": "tag", "title": "Tag", "required": false, "template": { "id": "tpl-tag" },
       "printerRole": "p", "repeat": "perRow", "copies": { "const": 1 },
       "columns": [ { "key": "name", "column": { "by-header": "name" } } ] }"#;

fn column_members() -> Vec<MemberSpec> {
    vec![
        MemberSpec::new(
            "card",
            template(
                json!([
                    tvar("name", true),
                    {"key": "pw", "kind": {"type": "secret"}, "label": "pw", "required": true}
                ]),
                vec![text_el("t", "{{name}} {{pw}}")],
            ),
        ),
        MemberSpec::new(
            "tag",
            template(json!([tvar("name", true)]), vec![text_el("t", "{{name}}")]),
        ),
    ]
}

fn column_table(sha: &str, pw: &str) -> Table {
    let mut t = file_table(
        &["name", "pw", "qty"],
        &rows(&[&["ann", pw, "1"], &["bob", pw, "1"]]),
    );
    t.source.sha256 = sha.repeat(32);
    t
}

fn plan_columns(pack: LabelPack, t: Table) -> Result<PackPlan, BatchError> {
    let spec = PackSpec::new(pack, column_members(), printers(), t);
    block_on(plan_pack(
        &Host,
        &Engine::new(),
        spec,
        &BatchConfig::default(),
        PlanOrigin::local_file(LocalFileProof::for_tests()),
        &Budget::default(),
    ))
}

#[test]
fn secret_column_run_not_resumable() {
    let plan = plan_columns(
        column_pack(PLAIN_MEMBER, "", r#"{ "const": 1 }"#, ""),
        column_table("ab", CANARY),
    )
    .unwrap();
    assert!(plan.contains_secrets());
    assert!(matches!(plan.state(), PlanState::Ready));
    let entries = all(&plan);
    assert!(
        entries
            .iter()
            .filter(|e| e.member_id == "card")
            .all(|e| e.secret)
    );
    assert!(
        entries
            .iter()
            .filter(|e| e.member_id == "tag")
            .all(|e| !e.secret)
    );
    // One chunk per member; only the card chunk holds secrets.
    let flags: Vec<bool> = plan.chunks().iter().map(|c| c.contains_secrets()).collect();
    assert_eq!(flags, [true, false]);
    assert_eq!(plan.preview().ready, 4);
}

#[test]
fn secret_from_data_file_warns_and_nothing_leaks() {
    let plan = plan_columns(
        column_pack(PLAIN_MEMBER, "", r#"{ "const": 1 }"#, ""),
        column_table("ab", CANARY),
    )
    .unwrap();
    assert!(
        plan.preview()
            .notices
            .iter()
            .any(|n| n.slug == "secret-from-data-file")
    );
    let mut everything = format!(
        "{plan:?}{:?}{:?}{}",
        plan.preview(),
        all(&plan),
        plan.digest()
    );
    everything.push_str(&format!("{:?}", plan.secret_mac().unwrap()));
    assert!(!leaks(&everything), "{everything}");
    // The sample is masked.
    let s = &plan.preview().members[0].sample[0].texts[0];
    assert!(s.masked && s.text.is_empty());
    // The hash of a file that holds keys stays out of the digest...
    let other = plan_columns(
        column_pack(PLAIN_MEMBER, "", r#"{ "const": 1 }"#, ""),
        column_table("cd", CANARY),
    )
    .unwrap();
    assert_eq!(plan.digest(), other.digest());
    // ...while for a file with no secret it is part of it (the control).
    let plain = |sha: &str| {
        let t = {
            let mut t = file_table(&["name", "qty"], &rows(&[&["ann", "1"]]));
            t.source.sha256 = sha.repeat(32);
            t
        };
        let pack = column_pack("", "", r#"{ "const": 1 }"#, "");
        let mut p = pack;
        p.members[0].columns.pop();
        let spec = PackSpec::new(
            p,
            vec![MemberSpec::new(
                "card",
                template(json!([tvar("name", true)]), vec![text_el("t", "{{name}}")]),
            )],
            printers(),
            t,
        );
        block_on(plan_pack(
            &Host,
            &Engine::new(),
            spec,
            &BatchConfig::default(),
            PlanOrigin::local_file(LocalFileProof::for_tests()),
            &Budget::default(),
        ))
        .unwrap()
    };
    assert_ne!(plain("ab").digest(), plain("cd").digest());
    // The MAC covers the column values: equal for equal values, different otherwise.
    let m1 = plan.secret_mac().unwrap().unwrap();
    let m2 = other.secret_mac().unwrap().unwrap();
    assert!(m1.matches(&m2));
    let changed = plan_columns(
        column_pack(PLAIN_MEMBER, "", r#"{ "const": 1 }"#, ""),
        column_table("ab", "another-value"),
    )
    .unwrap();
    assert_eq!(changed.digest(), plan.digest());
    assert!(!m1.matches(&changed.secret_mac().unwrap().unwrap()));
}

#[test]
fn secret_column_is_refused_for_an_unattended_source() {
    let spec = PackSpec::new(
        column_pack("", "", r#"{ "const": 1 }"#, ""),
        column_members()[..1].to_vec(),
        printers(),
        column_table("ab", CANARY),
    );
    let r = block_on(plan_pack(
        &Host,
        &Engine::new(),
        spec,
        &BatchConfig::default(),
        PlanOrigin::unattended(),
        &Budget::default(),
    ));
    assert!(matches!(r, Err(BatchError::PackSecretUntrusted)));
}

#[test]
fn include_copies_and_group_key_cannot_read_a_secret_column() {
    let include = r#""include": { "op": "eq", "path": "value.pw", "value": "x" },"#;
    let cases = [
        column_pack("", include, r#"{ "const": 1 }"#, ""),
        column_pack(
            "",
            "",
            r#"{ "column": { "by-header": "pw" }, "max": 9 }"#,
            "",
        ),
        column_pack("", "", r#"{ "const": 1 }"#, "pw"),
    ];
    for pack in cases {
        let t = column_table("ab", CANARY);
        let spec = PackSpec::new(pack, column_members()[..1].to_vec(), printers(), t);
        let r = block_on(plan_pack(
            &Host,
            &Engine::new(),
            spec,
            &BatchConfig::default(),
            PlanOrigin::local_file(LocalFileProof::for_tests()),
            &Budget::default(),
        ));
        let Err(e) = r else { panic!("accepted") };
        assert_eq!(e.code(), ErrorCode::EUnsupportedOption);
        assert!(!format!("{e}{e:?}").contains("CANARY"));
    }
}

#[test]
fn multi_line_column_value_in_a_local_file_run() {
    // A multi-line key in a data column is accepted only for a `multiline` Secret.
    let mut members = column_members();
    members[0].template.variables[1].kind =
        reyin_model::label::VariableKind::Secret { multiline: true };
    let key = "line one\nline two\n";
    let mut t = file_table(&["name", "pw", "qty"], &rows(&[&["ann", key, "1"]]));
    t.source.sha256 = "ab".repeat(32);
    let spec = PackSpec::new(
        column_pack("", "", r#"{ "const": 1 }"#, ""),
        members[..1].to_vec(),
        printers(),
        t,
    );
    let plan = block_on(plan_pack(
        &Host,
        &Engine::new(),
        spec,
        &BatchConfig::default(),
        PlanOrigin::local_file(LocalFileProof::for_tests()),
        &Budget::default(),
    ))
    .unwrap();
    // Recorded as observed: ready, or a generic data issue; never a leak.
    let shown = format!("{:?}{:?}", plan.preview(), all(&plan));
    assert!(!shown.contains("line one"));
}

// ---- hostile values over the key members (LP-842) ---------------------------------------

#[test]
fn key_text_too_long_invalid_and_hostile_matrix_over_key_members() {
    for hostile in ["^XA^FO10~DG", "a\u{1b}b", "a\0b", &"x".repeat(5000)] {
        // Text fields: name and fingerprint (maxLen 40 in the test templates).
        let plan = plan_keys(
            key_members(true),
            Table::from_entered(
                ["key_name", "key_type", "public_key", "fingerprint"],
                [[hostile, "Ed25519", PUB, hostile]],
            )
            .unwrap(),
            typed(),
            |sp| sp.options = PrintOptions::default(),
            Some(SecretText::from_prompt("short-key-text", true).unwrap()),
        )
        .unwrap();
        let printable = hostile.starts_with('^');
        if printable {
            // Text only, one label per entry.
            assert_eq!(plan.preview().ready, 3);
            assert_eq!(plan.preview().prints, 3);
        } else {
            // A control character, or 5,000 characters over the limit: invalid, never cut.
            assert!(plan.preview().invalid > 0, "{}", hostile.len());
            assert_eq!(plan.preview().ready, 0);
        }
    }
    // The key text itself: control characters and an oversize value are refused.
    for bad in ["a\u{1b}b", "a\0b"] {
        let plan = plan_keys(
            key_members(true),
            entered("SHA256:abc", PUB),
            typed(),
            |_| {},
            Some(SecretText::new(bad.to_owned())),
        )
        .unwrap();
        let EntryState::Invalid(i) = &all(&plan)[0].state else {
            panic!()
        };
        assert_eq!(i.code, "pack-secret-invalid");
    }
    let plan = plan_keys(
        key_members(true),
        entered("SHA256:abc", PUB),
        typed(),
        |_| {},
        Some(SecretText::from_prompt(&"k".repeat(5000), true).unwrap()),
    )
    .unwrap();
    let EntryState::Invalid(i) = &all(&plan)[0].state else {
        panic!()
    };
    assert_eq!(plan.preview().ready, 0);
    assert!(!i.message.is_empty());
}
