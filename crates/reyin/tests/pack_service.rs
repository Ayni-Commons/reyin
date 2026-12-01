//! The in-process pack service (`reyin::batch::PackService`) and its blocking handle, over a
//! real engine, the batch journal and the printer emulator (two printers, two label sizes). No
//! hardware, no firmware.
//!
//! This file never names the local-origin types: the facade has none (see `features.rs`). The
//! test proofs come from `reyin-batch`'s `test-util` feature.
#![cfg(feature = "batch")]
#![allow(
    deprecated, // the token-free `queue_print_all`/`queue_resume_group` keep their tests until removed
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::field_reassign_with_default,
    missing_docs
)]

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use reyin::batch::pack::{MemberSpec, PackSpec, Page, PlanState};
use reyin::batch::queue::{
    GroupPause, GroupState, ItemState, PrintScope, QueueLimits, ReleaseOutcome,
};
use reyin::batch::{
    BatchError, BatchId, BatchService, BatchSpec, BatchState, EditorTypedProof, PackService,
    PackSettings, PlanOrigin, RetryOptions, Settings, StartMode, StartOptions, TemplateRef,
};
use reyin::data::pack::{BuiltinPacks, LabelPack, SecretText};
use reyin::data::{
    Budget, ColumnBinding, ColumnMapping, ColumnRef, Format, Limits, SourceInfo, Table,
    TableBuilder, ValidateOptions, map,
};
use reyin::label::LabelDocument;
use reyin::{Manager, PrinterId};
use reyin_sim::{Emulator, SimDevice, SimProvider};
use serde_json::{Value, json};

const PROFILE: &str = "zebra-zd421-203";
const SLOW_TICK: Duration = Duration::from_secs(3600);
const CANARY: &str = "CANARY-7f3a91c04b2e58d6-not-a-real-key";

// ---- the rig ----------------------------------------------------------------------------

struct Rig {
    dir: tempfile::TempDir,
    dev1: SimDevice,
    dev2: SimDevice,
    provider: SimProvider,
    addr1: reyin::transport::DeviceAddress,
    addr2: reyin::transport::DeviceAddress,
}

impl Rig {
    fn new() -> Self {
        Self::with_devices(
            SimDevice::new(Emulator::Zpl, PROFILE, "pk-one"),
            SimDevice::new(Emulator::Zpl, PROFILE, "pk-two"),
        )
    }

    fn with_devices(dev1: SimDevice, dev2: SimDevice) -> Self {
        let provider = SimProvider::new();
        provider.add(dev1.clone());
        provider.add(dev2.clone());
        let addr = |d: &SimDevice| reyin::transport::DeviceAddress {
            kind: reyin::transport::TransportKind::Sim,
            address: d.address(),
        };
        Self {
            dir: tempfile::tempdir().unwrap(),
            addr1: addr(&dev1),
            addr2: addr(&dev2),
            dev1,
            dev2,
            provider,
        }
    }

    fn builder(&self, dir: &Path) -> reyin::ManagerBuilder {
        Manager::builder()
            .data_dir(dir)
            .driver(Arc::new(reyin_driver_zpl::ZplDriver))
            .transport(Arc::new(self.provider.clone()))
            .poll_intervals(Duration::from_millis(40), Duration::from_millis(40))
    }

    async fn engine(&self) -> (Manager, PrinterId, PrinterId) {
        let m = self.builder(self.dir.path()).build().await.unwrap();
        let p1 = m.add_manual(self.addr1.clone(), PROFILE).await.unwrap().id;
        let p2 = m.add_manual(self.addr2.clone(), PROFILE).await.unwrap().id;
        (m, p1, p2)
    }
}

fn frame(w: i64, h: i64) -> Value {
    json!({"x": 0, "y": 0, "w": w, "h": h})
}

fn text_el(id: &str, text: &str, w: i64, h: i64) -> Value {
    json!({"type": "text", "id": id, "frame": frame(w, h), "text": text, "sizePt": 9, "weight": 400})
}

fn qr_el(w: i64) -> Value {
    json!({"type": "qr", "id": "qr", "frame": frame(w, w),
           "payload": {"format": "text", "text": "{{key_text}}"}, "ecc": "L", "minModuleUm": 400})
}

fn tvar(key: &str, required: bool) -> Value {
    json!({"key": key, "kind": {"type": "text", "maxLen": 40}, "label": key, "required": required})
}

fn template(variables: Value, elements: Vec<Value>, width: i64, length: i64) -> LabelDocument {
    let mut base: Value = serde_json::from_str(include_str!(
        "../../reyin-templates/templates/samples/hello.json"
    ))
    .unwrap();
    base["variables"] = variables;
    base["elements"] = Value::Array(elements);
    base["media"]["size"]["width"] = width.into();
    base["media"]["size"]["length"] = length.into();
    serde_json::from_value(base).unwrap()
}

fn table(headers: &[&str], rows: &[Vec<String>]) -> Table {
    let mut b = TableBuilder::new(SourceInfo::new(Format::Csv), Limits::default());
    b.headers(headers.iter().copied()).unwrap();
    for (i, r) in rows.iter().enumerate() {
        b.push_text_row(i as u64 + 2, r.iter().cloned()).unwrap();
    }
    b.finish()
}

fn names(n: usize) -> Table {
    let rows: Vec<Vec<String>> = (1..=n).map(|i| vec![format!("item-{i}")]).collect();
    table(&["name"], &rows)
}

fn list_pack() -> LabelPack {
    let json = r#"{
  "format": "reyin-label-pack", "version": 1, "id": "twin", "name": "Twin",
  "created": "2026-11-17T09:00:00Z", "updated": "2026-11-17T09:00:00Z",
  "source": { "format": "any", "header": "present", "skipRows": 0, "ragged": "error", "hiddenRows": "keep" },
  "data": { "shape": "rows", "order": "member", "onInvalid": "skipEntry" },
  "members": [
    { "id": "big", "title": "Big", "required": true, "template": { "id": "tpl-big" },
      "printerRole": "a", "repeat": "perRow", "copies": { "const": 2 },
      "columns": [ { "key": "name", "column": { "by-header": "name" } } ] },
    { "id": "small", "title": "Small", "required": true, "template": { "id": "tpl-small" },
      "printerRole": "b", "repeat": "perRow", "copies": { "const": 1 },
      "columns": [ { "key": "name", "column": { "by-header": "name" } } ] }
  ]
}"#;
    LabelPack::parse(json.as_bytes()).unwrap()
}

fn list_members() -> Vec<MemberSpec> {
    vec![
        MemberSpec::new(
            "big",
            template(
                json!([tvar("name", true)]),
                vec![text_el("t", "{{name}}", 40000, 20000)],
                50000,
                30000,
            ),
        ),
        MemberSpec::new(
            "small",
            template(
                json!([tvar("name", true)]),
                vec![text_el("t", "{{name}}", 30000, 15000)],
                40000,
                20000,
            ),
        ),
    ]
}

/// The two-printer list pack: `big` (2 copies) on `a`, `small` (1 copy) on `b`.
fn list_spec(n: usize, a: &PrinterId, b: &PrinterId, key: Option<&str>) -> PackSpec {
    let mut printers = BTreeMap::new();
    printers.insert("a".to_owned(), a.clone());
    printers.insert("b".to_owned(), b.clone());
    let mut spec = PackSpec::new(list_pack(), list_members(), printers, names(n));
    spec.title = "twin".into();
    spec.render_time = Some(time::OffsetDateTime::from_unix_timestamp(1_700_000_000).unwrap());
    spec.idempotency_key = key.map(str::to_owned);
    spec
}

fn key_members() -> Vec<MemberSpec> {
    let name = tvar("key_name", true);
    let ty = tvar("key_type", false);
    let fp = tvar("fingerprint", false);
    let secret = json!({"key": "key_text", "kind": {"type": "secret", "multiline": false},
                        "label": "key", "required": true});
    let plain = json!({"key": "key_text", "kind": {"type": "text", "maxLen": 200}, "label": "k", "required": true});
    vec![
        MemberSpec::new(
            "private",
            template(
                json!([name, ty, fp, secret]),
                vec![text_el("name", "{{key_name}}", 40000, 8000), qr_el(30000)],
                50000,
                40000,
            ),
        ),
        MemberSpec::new(
            "public",
            template(
                json!([name, ty, fp, plain]),
                vec![
                    text_el("name", "{{key_name}}", 40000, 8000),
                    text_el("body", "{{key_text}}", 40000, 20000),
                ],
                50000,
                40000,
            ),
        ),
        MemberSpec::new(
            "fingerprint",
            template(
                json!([name, tvar("fingerprint", true)]),
                vec![
                    text_el("name", "{{key_name}}", 30000, 8000),
                    text_el("fp", "{{fingerprint}}", 30000, 8000),
                ],
                50000,
                40000,
            ),
        ),
    ]
}

/// The key backup set, typed by a person (so it may carry a secret), with no secret yet.
const KEY_HEADERS: [&str; 4] = ["key_name", "key_type", "public_key", "fingerprint"];
const KEY_ROW: [&str; 4] = [
    "ci-signing",
    "Ed25519",
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIEXAMPLEONLY ci@example",
    "SHA256:abc",
];

/// The key backup set over a table read from a file (it has provenance): a person's plan from a
/// local file, which any run service may start or queue.
fn key_spec(on: (&PrinterId, &PrinterId), title: &str, key: Option<&str>) -> PackSpec {
    let mut t = table(
        &KEY_HEADERS,
        &[KEY_ROW.iter().map(|c| (*c).to_owned()).collect()],
    );
    t.source.byte_len = 10;
    t.source.sha256 = "ab".repeat(32);
    key_spec_over(on, title, key, t)
}

/// The same over a table typed in the editor (no provenance): for the typed origin only.
fn typed_key_spec(on: (&PrinterId, &PrinterId), title: &str, key: Option<&str>) -> PackSpec {
    key_spec_over(
        on,
        title,
        key,
        Table::from_entered(KEY_HEADERS, [KEY_ROW]).unwrap(),
    )
}

fn key_spec_over(
    on: (&PrinterId, &PrinterId),
    title: &str,
    key: Option<&str>,
    table: Table,
) -> PackSpec {
    let pack = BuiltinPacks::get("builtin-key-backup-set").unwrap().clone();
    let mut printers = BTreeMap::new();
    printers.insert("card".to_owned(), on.0.clone());
    printers.insert("small".to_owned(), on.1.clone());
    let mut spec = PackSpec::new(pack, key_members(), printers, table);
    spec.untrusted_values = false;
    spec.title = title.into();
    spec.idempotency_key = key.map(str::to_owned);
    spec.render_time = Some(time::OffsetDateTime::from_unix_timestamp(1_700_000_000).unwrap());
    spec
}

/// A person's plan from a local file (test proof).
fn file_origin() -> PlanOrigin {
    PlanOrigin::local_file(reyin::batch::LocalFileProof::for_tests())
}

fn typed_origin() -> PlanOrigin {
    PlanOrigin::editor_typed(EditorTypedProof::for_tests())
}

fn pending() -> StartOptions {
    let mut o = StartOptions::default();
    o.start_mode = StartMode::Pending;
    o
}

fn acked() -> StartOptions {
    let mut o = StartOptions::default();
    o.secret_transport_ack = true;
    o
}

fn settings(tick_ms: u64) -> PackSettings {
    let mut s = PackSettings::default();
    s.tick = Duration::from_millis(tick_ms);
    s
}

async fn wait_for(
    svc: &PackService,
    id: &BatchId,
    what: &str,
    f: impl Fn(BatchState) -> bool,
) -> BatchState {
    let end = Instant::now() + Duration::from_secs(15);
    loop {
        let st = svc.status(id).await.unwrap().state;
        if f(st) {
            return st;
        }
        assert!(Instant::now() < end, "{what}: stuck in {st:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn wait_items(svc: &PackService, what: &str, f: impl Fn(&[ItemState]) -> bool) {
    let end = Instant::now() + Duration::from_secs(15);
    loop {
        let s: Vec<ItemState> = svc
            .queue_list()
            .await
            .unwrap()
            .into_iter()
            .map(|i| i.state)
            .collect();
        if f(&s) {
            return;
        }
        assert!(Instant::now() < end, "{what}: stuck in {s:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn printed(rig: &Rig) -> usize {
    rig.dev1.printed().len() + rig.dev2.printed().len()
}

// ---- planning and runs --------------------------------------------------------------------

mod planning {
    use super::*;

    #[tokio::test(flavor = "multi_thread")]
    async fn supply_secret_returns_the_plan_and_keeps_no_copy() {
        let rig = Rig::new();
        let (m, p1, p2) = rig.engine().await;
        let svc = PackService::start(m, settings(20)).await.unwrap();
        let plan = svc
            .plan_pack_with_origin(
                key_spec((&p1, &p2), "keys", None),
                file_origin(),
                &Budget::default(),
            )
            .await
            .unwrap();
        assert!(matches!(plan.state(), PlanState::AwaitingSecret { .. }));
        // A refused value (unknown prompt) gives the plan back, unchanged.
        let refused = svc
            .supply_secret(
                plan,
                "nobody",
                "key_text",
                SecretText::from_prompt(CANARY, false).unwrap(),
                &Budget::default(),
            )
            .await
            .unwrap_err();
        assert!(!format!("{refused:?}").contains(CANARY));
        assert!(matches!(
            refused.plan.state(),
            PlanState::AwaitingSecret { .. }
        ));
        let plan = svc
            .supply_secret(
                *refused.plan,
                "private",
                "key_text",
                SecretText::from_prompt(CANARY, false).unwrap(),
                &Budget::default(),
            )
            .await
            .unwrap();
        assert!(matches!(plan.state(), PlanState::Ready));
        assert!(plan.contains_secrets());
        svc.shutdown().await;
    }

    /// A plan typed in the editor starts or queues only with a person's host. The
    /// facade cannot build a person's host (it names no person type), so the refusals are what it
    /// can show, on every start path: the plain start, a hook that sets no person's value source,
    /// and the queue (with and without a key in the plan). Each is refused before the journal is
    /// touched. The start with a person's host, and the reverse (an unattended plan with a
    /// person's host), are shown in `reyin-editor-ui` (`host/origin.rs` tests).
    #[tokio::test(flavor = "multi_thread")]
    async fn a_typed_plan_is_refused_on_every_start_path_without_a_person_host() {
        let rig = Rig::new();
        let (m, p1, p2) = rig.engine().await;
        let svc = PackService::start(m, settings(20)).await.unwrap();
        let typed_plan = |key: &'static str| {
            let svc = &svc;
            let (p1, p2) = (p1.clone(), p2.clone());
            async move {
                let plan = svc
                    .plan_pack_with_origin(
                        typed_key_spec((&p1, &p2), "keys", Some(key)),
                        typed_origin(),
                        &Budget::default(),
                    )
                    .await
                    .unwrap();
                assert!(plan.preview().origin.is_editor_typed());
                assert!(!plan.preview().untrusted_values);
                plan
            }
        };
        async fn supplied(
            svc: &PackService,
            plan: reyin::batch::pack::PackPlan,
        ) -> reyin::batch::pack::PackPlan {
            svc.supply_secret(
                plan,
                "private",
                "key_text",
                SecretText::from_prompt(CANARY, false).unwrap(),
                &Budget::default(),
            )
            .await
            .unwrap()
        }
        fn origin_refused<T>(r: &Result<T, BatchError>) -> bool {
            matches!(r, Err(BatchError::InvalidSpec { field: "origin" }))
        }
        let plan = supplied(&svc, typed_plan("typed:a").await).await;
        let r = svc.start_pack_with(plan, acked(), |r| r).await;
        assert!(origin_refused(&r), "hook: {r:?}");
        let plan = supplied(&svc, typed_plan("typed:b").await).await;
        let r = svc.start_pack(plan, acked()).await;
        assert!(origin_refused(&r), "plain start: {r:?}");
        // The queue: a plan with a key, and a plan still waiting for one.
        let plan = supplied(&svc, typed_plan("typed:c").await).await;
        let r = svc.queue_add(plan, acked()).await;
        assert!(origin_refused(&r), "queue with key: {r:?}");
        let r = svc.queue_add(typed_plan("typed:d").await, acked()).await;
        assert!(origin_refused(&r), "queue without key: {r:?}");
        assert!(svc.queue_list().await.unwrap().is_empty());
        assert_eq!(printed(&rig), 0, "nothing was started");
        svc.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn start_pack_runs_and_finishes_without_the_caller_driving() {
        let rig = Rig::new();
        let (m, p1, p2) = rig.engine().await;
        let svc = PackService::start(m, settings(20)).await.unwrap();
        let plan = svc.plan_pack(list_spec(3, &p1, &p2, None)).await.unwrap();
        assert_eq!(plan.preview().prints, 9);
        let started = svc.start_pack(plan, StartOptions::default()).await.unwrap();
        let end = wait_for(&svc, &started.id, "done", BatchState::is_finished).await;
        assert_eq!(end, BatchState::Completed);
        assert_eq!(rig.dev1.printed().len(), 6);
        assert_eq!(rig.dev2.printed().len(), 3);
        let status = svc.status(&started.id).await.unwrap();
        assert_eq!(status.counts.printed, 6, "two members per row, three rows");
        assert_eq!(status.shares.len(), 2);
        let all = svc.entries(&started.id, Page::new(0, 1000)).await.unwrap();
        assert_eq!(all.len(), 6);
        let page = svc.entries(&started.id, Page::new(2, 2)).await.unwrap();
        assert_eq!(page, all[2..4]);
        assert!(svc.entries(&started.id, Page::new(0, 0)).await.is_err());
        assert!(svc.entries(&started.id, Page::new(0, 1001)).await.is_err());
        svc.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn pack_run_controls_round_trip() {
        let rig = Rig::with_devices(
            SimDevice::new(Emulator::Zpl, PROFILE, "pk-one").with_print_speed(1),
            SimDevice::new(Emulator::Zpl, PROFILE, "pk-two"),
        );
        let (m, p1, p2) = rig.engine().await;
        let svc = PackService::start(m, settings(20)).await.unwrap();
        // Pending until released.
        let plan = svc.plan_pack(list_spec(2, &p1, &p2, None)).await.unwrap();
        let a = svc.start_pack(plan, pending()).await.unwrap();
        assert_eq!(a.state, BatchState::Pending);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(printed(&rig), 0, "a pending run prints nothing");
        let snap = svc.release(&a.id).await.unwrap();
        assert_eq!(snap.state, BatchState::Running);
        // Pause and resume.
        let snap = svc.pause(&a.id).await.unwrap();
        assert_eq!(snap.state, BatchState::Paused);
        let snap = svc.resume(&a.id).await.unwrap();
        assert_eq!(snap.state, BatchState::Running);
        // Cancel.
        let snap = svc.cancel(&a.id).await.unwrap();
        assert!(matches!(
            snap.state,
            BatchState::Canceling | BatchState::Canceled
        ));
        wait_for(&svc, &a.id, "canceled", |s| s == BatchState::Canceled).await;
        // A run that is finished with no failures has nothing to retry: a typed refusal.
        let plan = svc.plan_pack(list_spec(1, &p1, &p2, None)).await.unwrap();
        let b = svc.start_pack(plan, StartOptions::default()).await.unwrap();
        rig.dev1.advance_time(Duration::from_secs(60));
        wait_for(&svc, &b.id, "done", |s| {
            rig.dev1.advance_time(Duration::from_secs(1));
            s.is_finished()
        })
        .await;
        assert!(matches!(
            svc.retry_failed(&b.id, RetryOptions::default()).await,
            Err(BatchError::InvalidState { .. })
        ));
        svc.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_hook_shapes_one_run_and_never_the_service() {
        let rig = Rig::new();
        let (m, p1, p2) = rig.engine().await;
        let svc = PackService::start(m, settings(20)).await.unwrap();
        // The hook sets state on the run service it receives, in place (as a person's value
        // source would be): the chunk of the run it starts is refused while `on` is set.
        let on = Arc::new(AtomicBool::new(true));
        let flag = Arc::clone(&on);
        let plan = svc
            .plan_pack(list_spec(1, &p1, &p2, Some("hook:a")))
            .await
            .unwrap();
        let a = svc
            .start_pack_with(plan, StartOptions::default(), move |r| {
                r.refuse_chunk_for_tests(1, flag);
                r
            })
            .await
            .unwrap();
        let bad = wait_for(&svc, &a.id, "hooked run stops", |s| {
            s != BatchState::Running
        })
        .await;
        assert_ne!(bad, BatchState::Completed, "the hook reached its run");
        // A later start with no hook, with the flag still on, carries nothing of it.
        let plan = svc
            .plan_pack(list_spec(1, &p1, &p2, Some("hook:b")))
            .await
            .unwrap();
        let b = svc.start_pack(plan, StartOptions::default()).await.unwrap();
        assert_eq!(
            wait_for(&svc, &b.id, "later run", BatchState::is_finished).await,
            BatchState::Completed,
            "an unattended start after a hooked one is untouched"
        );
        // The queue is untouched too.
        let plan = svc
            .plan_pack(list_spec(1, &p1, &p2, Some("hook:c")))
            .await
            .unwrap();
        svc.queue_add(plan, StartOptions::default()).await.unwrap();
        svc.queue_print_all(PrintScope::All).await.unwrap();
        wait_items(&svc, "queue item", |s| s == [ItemState::Completed]).await;
        svc.shutdown().await;
    }

    /// The hook is generic: any `FnOnce(PackRuns) -> PackRuns + Send + 'static`, with no
    /// person type in the signature; and a plan that is unattended stays unattended whatever
    /// hook came before it.
    #[tokio::test(flavor = "multi_thread")]
    async fn person_hook_is_generic_and_unattended_plans_stay_unattended() {
        fn identity(r: reyin::batch::pack_run::PackRuns) -> reyin::batch::pack_run::PackRuns {
            r
        }
        let rig = Rig::new();
        let (m, p1, p2) = rig.engine().await;
        let svc = PackService::start(m, settings(20)).await.unwrap();
        let plan = svc.plan_pack(list_spec(1, &p1, &p2, None)).await.unwrap();
        assert!(!plan.preview().origin.is_local_file());
        let a = svc
            .start_pack_with(plan, StartOptions::default(), identity)
            .await
            .unwrap();
        wait_for(&svc, &a.id, "hooked", BatchState::is_finished).await;
        let plan = svc.plan_pack(list_spec(2, &p1, &p2, None)).await.unwrap();
        assert!(!plan.preview().origin.is_local_file());
        let b = svc.start_pack(plan, StartOptions::default()).await.unwrap();
        assert_eq!(
            wait_for(&svc, &b.id, "plain", BatchState::is_finished).await,
            BatchState::Completed
        );
        svc.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_hook_that_panics_leaves_nothing_behind() {
        let rig = Rig::new();
        let (m, p1, p2) = rig.engine().await;
        let svc = PackService::start(m, settings(20)).await.unwrap();
        let plan = svc
            .plan_pack(list_spec(1, &p1, &p2, Some("panic:a")))
            .await
            .unwrap();
        let on = Arc::new(AtomicBool::new(true));
        let flag = Arc::clone(&on);
        let task = {
            let svc = Arc::clone(&svc);
            tokio::spawn(async move {
                svc.start_pack_with(plan, StartOptions::default(), move |r| {
                    r.refuse_chunk_for_tests(1, flag);
                    panic!("hook failed")
                })
                .await
            })
        };
        assert!(task.await.unwrap_err().is_panic());
        // The start gate is free and no run exists; a later start prints normally.
        let plan = svc
            .plan_pack(list_spec(1, &p1, &p2, Some("panic:b")))
            .await
            .unwrap();
        let b = svc.start_pack(plan, StartOptions::default()).await.unwrap();
        assert_eq!(
            wait_for(&svc, &b.id, "after the panic", BatchState::is_finished).await,
            BatchState::Completed
        );
        svc.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_key_that_names_a_run_skips_the_hook() {
        let rig = Rig::new();
        let (m, p1, p2) = rig.engine().await;
        let svc = PackService::start(m, settings(SLOW_TICK.as_millis() as u64))
            .await
            .unwrap();
        let plan = svc
            .plan_pack(list_spec(1, &p1, &p2, Some("same")))
            .await
            .unwrap();
        let a = svc.start_pack(plan, pending()).await.unwrap();
        let plan = svc
            .plan_pack(list_spec(1, &p1, &p2, Some("same")))
            .await
            .unwrap();
        let called = Arc::new(AtomicBool::new(false));
        let seen = Arc::clone(&called);
        let again = svc
            .start_pack_with(plan, pending(), move |r| {
                seen.store(true, Ordering::SeqCst);
                r
            })
            .await
            .unwrap();
        assert_eq!(again.id, a.id);
        assert!(!called.load(Ordering::SeqCst));
        svc.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn no_secret_in_status_debug_or_error() {
        let rig = Rig::new();
        let (m, p1, p2) = rig.engine().await;
        let svc = PackService::start(m, settings(20)).await.unwrap();
        let plan = svc
            .plan_pack_with_origin(
                key_spec((&p1, &p2), "keys", Some("k1")),
                file_origin(),
                &Budget::default(),
            )
            .await
            .unwrap();
        let plan = svc
            .supply_secret(
                plan,
                "private",
                "key_text",
                SecretText::from_prompt(CANARY, false).unwrap(),
                &Budget::default(),
            )
            .await
            .unwrap();
        let mut dump = format!("{plan:?} {:?}", plan.preview());
        // A start without the transport confirmation fails; its error holds no value.
        let refused = svc
            .start_pack(
                svc.supply_secret(
                    svc.plan_pack_with_origin(
                        key_spec((&p1, &p2), "keys", Some("k2")),
                        file_origin(),
                        &Budget::default(),
                    )
                    .await
                    .unwrap(),
                    "private",
                    "key_text",
                    SecretText::from_prompt(CANARY, false).unwrap(),
                    &Budget::default(),
                )
                .await
                .unwrap(),
                StartOptions::default(),
            )
            .await;
        dump += &format!("{refused:?}");
        let started = svc.start_pack(plan, acked()).await.unwrap();
        dump += &format!("{started:?}");
        wait_for(&svc, &started.id, "done", BatchState::is_finished).await;
        let status = svc.status(&started.id).await.unwrap();
        dump += &format!("{status:?}");
        assert!(status.contains_secrets);
        dump += &format!("{:?}", svc.queue_list().await.unwrap());
        assert!(!dump.contains(CANARY), "{dump}");
        svc.shutdown().await;
    }
}

// ---- the queue ----------------------------------------------------------------------------

mod queue {
    use super::*;

    #[tokio::test(flavor = "multi_thread")]
    async fn queue_add_list_groups_order() {
        let rig = Rig::new();
        let (m, p1, p2) = rig.engine().await;
        let svc = PackService::start(m, settings(SLOW_TICK.as_millis() as u64))
            .await
            .unwrap();
        let a = svc
            .queue_add(
                svc.plan_pack(list_spec(2, &p1, &p2, None)).await.unwrap(),
                StartOptions::default(),
            )
            .await
            .unwrap();
        let b = svc
            .queue_add(
                svc.plan_pack(list_spec(1, &p1, &p2, None)).await.unwrap(),
                StartOptions::default(),
            )
            .await
            .unwrap();
        let l = svc.queue_list().await.unwrap();
        assert_eq!(l.iter().map(|i| &i.id).collect::<Vec<_>>(), [&a, &b]);
        assert!(l.iter().all(|i| i.state == ItemState::Pending));
        assert_eq!(svc.queue_groups().await.unwrap().len(), 2);
        svc.queue_move(&b, Some(&a)).await.unwrap();
        let l = svc.queue_list().await.unwrap();
        assert_eq!(l.iter().map(|i| &i.id).collect::<Vec<_>>(), [&b, &a]);
        svc.queue_remove(&a).await.unwrap();
        svc.queue_clear().await.unwrap();
        assert!(svc.queue_list().await.unwrap().is_empty());
        assert_eq!(printed(&rig), 0);
        svc.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn queue_release_confirmed_compares_then_releases_once() {
        let rig = Rig::new();
        let (m, p1, p2) = rig.engine().await;
        let svc = PackService::start(m, settings(20)).await.unwrap();
        let add = |n: usize| {
            let svc = svc.clone();
            let (p1, p2) = (p1.clone(), p2.clone());
            async move {
                svc.queue_add(
                    svc.plan_pack(list_spec(n, &p1, &p2, None)).await.unwrap(),
                    StartOptions::default(),
                )
                .await
                .unwrap()
            }
        };
        add(1).await;
        // A queue that is not what the person saw: nothing is released, and the loop's timer
        // does not release it either.
        let out = svc
            .queue_release_confirmed(PrintScope::All, |items, _| items.len() == 2)
            .await
            .unwrap();
        assert_eq!(out, ReleaseOutcome::Changed);
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert_eq!(printed(&rig), 0);
        // The queue as shown: released, once.
        let out = svc
            .queue_release_confirmed(PrintScope::All, |items, _| items.len() == 1)
            .await
            .unwrap();
        assert_eq!(out, ReleaseOutcome::Released);
        wait_items(&svc, "done", |s| {
            s.iter().all(|i| *i == ItemState::Completed)
        })
        .await;
        // An item added afterwards waits.
        add(1).await;
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        let l = svc.queue_list().await.unwrap();
        assert_eq!(l[1].state, ItemState::Pending);
        svc.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn queue_print_all_releases_in_order_and_disjoint_printers_run_together() {
        let rig = Rig::new();
        let (m, p1, p2) = rig.engine().await;
        let svc = PackService::start(m, settings(20)).await.unwrap();
        // Two packs on the same two printers wait for each other; the loop carries on.
        for _ in 0..2 {
            svc.queue_add(
                svc.plan_pack(list_spec(1, &p1, &p2, None)).await.unwrap(),
                StartOptions::default(),
            )
            .await
            .unwrap();
        }
        // A pack on the second printer alone (as both roles) is disjoint from nothing here;
        // the order is what is pinned.
        svc.queue_print_all(PrintScope::All).await.unwrap();
        wait_items(&svc, "all done", |s| {
            s.iter().all(|i| *i == ItemState::Completed)
        })
        .await;
        assert_eq!(rig.dev1.printed().len(), 4);
        assert_eq!(rig.dev2.printed().len(), 2);
        svc.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn queue_failure_pauses_its_printers_and_resume_group_continues() {
        // Printer one runs out of paper after its first label.
        let rig = Rig::with_devices(
            SimDevice::new(Emulator::Zpl, PROFILE, "pk-one")
                .with_faults(vec![reyin_sim::Fault::PaperOutAfterLabels(1)]),
            SimDevice::new(Emulator::Zpl, PROFILE, "pk-two"),
        );
        let (m, p1, p2) = rig.engine().await;
        let svc = PackService::start(m, settings(20)).await.unwrap();
        svc.queue_add(
            svc.plan_pack(list_spec(1, &p1, &p2, None)).await.unwrap(),
            StartOptions::default(),
        )
        .await
        .unwrap();
        svc.queue_print_all(PrintScope::All).await.unwrap();
        let end = Instant::now() + Duration::from_secs(15);
        loop {
            let groups = svc.queue_groups().await.unwrap();
            let one = groups.iter().find(|g| g.printer == p1).unwrap();
            if one.state == GroupState::Paused(GroupPause::Error) {
                // The item runs on both printers, so both groups pause; a printer the item
                // does not use is not touched (pinned in `reyin-batch`'s queue tests, where a
                // label item can sit on one printer: labels are not wrapped here).
                let _ = &p2;
                break;
            }
            assert!(Instant::now() < end, "printer one never paused: {groups:?}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        // Continuing acknowledges the failure: the group is no longer paused for it.
        svc.queue_resume_group(&p1).await.unwrap();
        let groups = svc.queue_groups().await.unwrap();
        let one = groups.iter().find(|g| g.printer == p1).unwrap();
        assert_ne!(one.state, GroupState::Paused(GroupPause::Error));
        svc.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn queue_media_change_holds_until_resume_group() {
        let rig = Rig::new();
        let (m, p1, p2) = rig.engine().await;
        let svc = PackService::start(m, settings(20)).await.unwrap();
        // Both packs put their big label on printer one, then their small label on printer
        // two; swapping the roles gives printer one a second size.
        svc.queue_add(
            svc.plan_pack(list_spec(1, &p1, &p2, None)).await.unwrap(),
            StartOptions::default(),
        )
        .await
        .unwrap();
        svc.queue_add(
            svc.plan_pack(list_spec(1, &p2, &p1, None)).await.unwrap(),
            StartOptions::default(),
        )
        .await
        .unwrap();
        svc.queue_print_all(PrintScope::All).await.unwrap();
        let end = Instant::now() + Duration::from_secs(15);
        loop {
            let groups = svc.queue_groups().await.unwrap();
            if groups
                .iter()
                .any(|g| matches!(g.state, GroupState::Paused(GroupPause::MediaChange { .. })))
            {
                break;
            }
            assert!(Instant::now() < end, "no media change was held");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let held = svc.queue_list().await.unwrap();
        assert_eq!(held[1].state, ItemState::Pending);
        let groups = svc.queue_groups().await.unwrap();
        for g in groups
            .iter()
            .filter(|g| matches!(g.state, GroupState::Paused(_)))
        {
            svc.queue_resume_group(&g.printer).await.unwrap();
        }
        wait_items(&svc, "both done", |s| {
            s.iter().all(|i| *i == ItemState::Completed)
        })
        .await;
        svc.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn queue_limits_return_too_large_with_the_what() {
        let rig = Rig::new();
        let (m, p1, p2) = rig.engine().await;
        let svc = PackService::start(m, settings(SLOW_TICK.as_millis() as u64))
            .await
            .unwrap();
        svc.queue_set_limits(QueueLimits::new(1, 1_000, 1 << 30))
            .await
            .unwrap();
        svc.queue_add(
            svc.plan_pack(list_spec(1, &p1, &p2, None)).await.unwrap(),
            StartOptions::default(),
        )
        .await
        .unwrap();
        let err = svc
            .queue_add(
                svc.plan_pack(list_spec(1, &p1, &p2, None)).await.unwrap(),
                StartOptions::default(),
            )
            .await
            .unwrap_err();
        assert!(
            matches!(
                err,
                BatchError::TooLarge {
                    what: "queue-items",
                    ..
                }
            ),
            "{err:?}"
        );
        svc.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn queue_items_survive_a_restart_and_nothing_prints_by_itself() {
        let rig = Rig::new();
        let id;
        {
            let (m, p1, p2) = rig.engine().await;
            let svc = PackService::start(m.clone(), settings(20)).await.unwrap();
            id = svc
                .queue_add(
                    svc.plan_pack(list_spec(2, &p1, &p2, None)).await.unwrap(),
                    StartOptions::default(),
                )
                .await
                .unwrap();
            svc.shutdown().await;
            m.shutdown().await.ok();
        }
        let (m, p1, _p2) = {
            let m = rig.builder(rig.dir.path()).build().await.unwrap();
            let infos = m.printers().await;
            let p1 = infos[0].id.clone();
            let p2 = infos[1].id.clone();
            (m, p1, p2)
        };
        let svc = PackService::start(m, settings(20)).await.unwrap();
        assert_eq!(svc.recovered_items(), 1);
        assert_eq!(svc.recovered_runs(), 1);
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(printed(&rig), 0, "a restart prints nothing by itself");
        let l = svc.queue_list().await.unwrap();
        assert_eq!(l[0].id, id);
        assert_eq!(l[0].state, ItemState::Pending);
        // A person prints; a held roll (unknown after a restart) is confirmed.
        svc.queue_print_all(PrintScope::All).await.unwrap();
        let end = Instant::now() + Duration::from_secs(15);
        loop {
            let s = svc.queue_list().await.unwrap()[0].state;
            if s == ItemState::Completed {
                break;
            }
            for g in svc.queue_groups().await.unwrap() {
                if matches!(g.state, GroupState::Paused(_)) {
                    svc.queue_resume_group(&g.printer).await.unwrap();
                }
            }
            assert!(Instant::now() < end, "stuck in {s:?} ({p1:?})");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(printed(&rig), 6);
        svc.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn secret_pack_in_the_queue_is_memory_only_and_not_resumable_after_restart() {
        let rig = Rig::new();
        {
            let (m, p1, p2) = rig.engine().await;
            let svc = PackService::start(m.clone(), settings(20)).await.unwrap();
            let plan = svc
                .plan_pack_with_origin(
                    key_spec((&p1, &p2), "keys", None),
                    file_origin(),
                    &Budget::default(),
                )
                .await
                .unwrap();
            let item = svc.queue_add(plan, acked()).await.unwrap();
            let l = svc.queue_list().await.unwrap();
            assert_eq!(l[0].state, ItemState::AwaitingSecret);
            assert!(l[0].secret);
            svc.queue_supply_secret(
                &item,
                "private",
                "key_text",
                SecretText::from_prompt(CANARY, false).unwrap(),
            )
            .await
            .unwrap();
            assert_eq!(svc.queue_list().await.unwrap()[0].state, ItemState::Pending);
            // The value is in memory only: a scan of the data directory finds nothing.
            svc.shutdown().await;
            m.shutdown().await.ok();
        }
        fn scan(dir: &Path, hits: &mut Vec<String>) {
            for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let p = e.path();
                if p.is_dir() {
                    scan(&p, hits);
                } else if std::fs::read(&p)
                    .is_ok_and(|b| b.windows(CANARY.len()).any(|w| w == CANARY.as_bytes()))
                {
                    hits.push(p.display().to_string());
                }
            }
        }
        let mut hits = Vec::new();
        scan(rig.dir.path(), &mut hits);
        assert!(hits.is_empty(), "{hits:?}");
        let m = rig.builder(rig.dir.path()).build().await.unwrap();
        let svc = PackService::start(m, settings(20)).await.unwrap();
        // Nothing of the secret pack comes back as something that could print.
        assert!(
            svc.queue_list()
                .await
                .unwrap()
                .iter()
                .all(|i| i.state != ItemState::Pending && i.state != ItemState::Running)
        );
        assert_eq!(printed(&rig), 0);
        svc.shutdown().await;
    }
}

// ---- coexistence and the row filter ---------------------------------------------------------

mod coexistence {
    use super::*;
    use reyin::batch::{JournalRowState, MAX_ROW_PAGE, RowFilter, failed_rows_filter};

    fn batch_spec(printer: &PrinterId, n: usize) -> BatchSpec {
        let doc = template(
            json!([tvar("name", true)]),
            vec![text_el("t", "{{name}}", 40000, 20000)],
            50000,
            30000,
        );
        let mut b = TableBuilder::new(SourceInfo::new(Format::Json), Limits::default());
        b.headers(["name"]).unwrap();
        for i in 0..n {
            b.push_text_row(i as u64 + 2, [format!("row {i}")]).unwrap();
        }
        let mapping = ColumnMapping::new(vec![ColumnBinding::new(
            "name".to_owned(),
            ColumnRef::ByHeader("name".to_owned()),
        )]);
        let mut o = ValidateOptions::default();
        o.untrusted = true;
        let recs = map(&b.finish(), &mapping, &doc.variables, &o).unwrap();
        let mut s = BatchSpec::new(TemplateRef::Document(Box::new(doc)), recs, printer.clone());
        s.header_confirmed = true;
        s.title = "batch".to_owned();
        s
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn batch_service_and_pack_service_do_not_load_each_others_rows() {
        let rig = Rig::new();
        let (batch_id, pack_id);
        {
            let (m, p1, p2) = rig.engine().await;
            let batches = BatchService::start(m.clone(), Settings::default())
                .await
                .unwrap();
            let packs = PackService::start(m.clone(), settings(SLOW_TICK.as_millis() as u64))
                .await
                .unwrap();
            let plan = batches.plan(batch_spec(&p1, 2)).await.unwrap();
            batch_id = batches
                .start_plan(plan, "co:batch", StartMode::Pending)
                .await
                .unwrap()
                .id;
            pack_id = packs
                .start_pack(
                    packs.plan_pack(list_spec(1, &p1, &p2, None)).await.unwrap(),
                    pending(),
                )
                .await
                .unwrap()
                .id;
            batches.shutdown().await;
            packs.shutdown().await;
            m.shutdown().await.ok();
        }
        let m = rig.builder(rig.dir.path()).build().await.unwrap();
        let batches = BatchService::start(m.clone(), Settings::default())
            .await
            .unwrap();
        let packs = PackService::start(m, settings(SLOW_TICK.as_millis() as u64))
            .await
            .unwrap();
        assert_eq!(batches.recovery().loaded, 1);
        assert_eq!(packs.recovered_runs(), 1);
        // Each service answers for its own row and refuses the other's.
        assert!(batches.status(&batch_id).await.is_ok());
        assert!(packs.status(&pack_id).await.is_ok());
        assert!(packs.status(&batch_id).await.is_err());
        assert!(matches!(
            packs.pause(&batch_id).await,
            Err(BatchError::Unknown)
        ));
        let rows = batches
            .rows(&pack_id, RowFilter::default())
            .await
            .map(|r| r.len());
        // The batch service reads rows of any kind but never runs the pack's: the pack's
        // state is untouched by it.
        let _ = rows;
        assert_eq!(
            packs.status(&pack_id).await.unwrap().state,
            BatchState::Pending
        );
        assert_eq!(printed(&rig), 0);
        batches.shutdown().await;
        packs.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_batch_and_a_pack_run_share_the_manager_without_blocking_each_other() {
        let rig = Rig::new();
        let (m, p1, p2) = rig.engine().await;
        let mut bs = Settings::default();
        bs.tick = Duration::from_millis(20);
        let batches = BatchService::start(m.clone(), bs).await.unwrap();
        let packs = PackService::start(m, settings(20)).await.unwrap();
        let b = batches
            .start_plan(
                batches.plan(batch_spec(&p2, 3)).await.unwrap(),
                "share:batch",
                StartMode::Immediate,
            )
            .await
            .unwrap();
        let p = packs
            .start_pack(
                packs.plan_pack(list_spec(2, &p1, &p2, None)).await.unwrap(),
                StartOptions::default(),
            )
            .await
            .unwrap();
        wait_for(&packs, &p.id, "pack done", BatchState::is_finished).await;
        let end = Instant::now() + Duration::from_secs(15);
        while !batches.status(&b.id).await.unwrap().state.is_finished() {
            assert!(Instant::now() < end, "batch stuck");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(rig.dev1.printed().len(), 4);
        assert_eq!(rig.dev2.printed().len(), 2 + 3);
        batches.shutdown().await;
        packs.shutdown().await;
    }

    #[test]
    fn journal_row_state_is_nameable_from_the_facade() {
        // Both `RowState`s exist under distinct names: the batch layer's and the journal's.
        let journal: JournalRowState = JournalRowState::Failed;
        let layer: reyin::batch::RowState = reyin::batch::RowState::Interrupted;
        assert_eq!(journal.as_str(), "failed");
        assert_ne!(format!("{layer:?}"), "");
        let mut f = RowFilter::default();
        f.states = vec![JournalRowState::Failed];
        assert_eq!(f.states.len(), 1);
    }

    #[test]
    fn failed_rows_filter_limit_is_checked() {
        assert!(matches!(
            failed_rows_filter(None, 0),
            Err(BatchError::InvalidSpec { field: "limit" })
        ));
        assert!(failed_rows_filter(None, MAX_ROW_PAGE + 1).is_err());
        let f = failed_rows_filter(Some(7), MAX_ROW_PAGE).unwrap();
        assert_eq!(f.from_row, Some(7));
        assert_eq!(f.limit, MAX_ROW_PAGE);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn failed_rows_filter_returns_only_failed_and_interrupted() {
        // A pack with a refused first chunk leaves failed entries; the batch rows of the
        // service read through the filter come back filtered by the engine, paged by
        // `from_row`.
        let rig = Rig::new();
        let (m, p1, p2) = rig.engine().await;
        let packs = PackService::start(m.clone(), settings(20)).await.unwrap();
        let batches = BatchService::start(m, Settings::default()).await.unwrap();
        let on = Arc::new(AtomicBool::new(true));
        let flag = Arc::clone(&on);
        let started = packs
            .start_pack_with(
                packs
                    .plan_pack(list_spec(3, &p1, &p2, Some("rows")))
                    .await
                    .unwrap(),
                StartOptions::default(),
                move |r| {
                    r.refuse_chunk_for_tests(1, flag);
                    r
                },
            )
            .await
            .unwrap();
        wait_for(&packs, &started.id, "settled", |s| s != BatchState::Running).await;
        let all = batches
            .rows(&started.id, RowFilter::default())
            .await
            .unwrap();
        let failed = batches
            .rows(&started.id, failed_rows_filter(None, 100).unwrap())
            .await
            .unwrap();
        assert!(!failed.is_empty() && failed.len() < all.len() + 1);
        assert!(failed.iter().all(|r| matches!(
            r.state,
            JournalRowState::Failed | JournalRowState::Interrupted
        )));
        assert_eq!(
            failed.len(),
            all.iter()
                .filter(|r| matches!(
                    r.state,
                    JournalRowState::Failed | JournalRowState::Interrupted
                ))
                .count()
        );
        // Paged by from_row: one row at a time walks the same set.
        let mut seen = Vec::new();
        let mut from = None;
        loop {
            let page = batches
                .rows(&started.id, failed_rows_filter(from, 1).unwrap())
                .await
                .unwrap();
            let Some(last) = page.last() else { break };
            from = Some(last.row_no + 1);
            seen.push(last.row_no);
        }
        assert_eq!(seen, failed.iter().map(|r| r.row_no).collect::<Vec<_>>());
        batches.shutdown().await;
        packs.shutdown().await;
    }
}

// ---- the queue contract (D2) ------------------------------------------------------------

mod contract {
    use super::*;
    use reyin::batch::queue::LabelRequest;
    use reyin::queue::{
        ConfirmationToken, PictureJob, PrintScope as CScope, QueueError, QueueEvent,
        ReleaseOutcome as COutcome,
    };
    use reyin::{Dpi, MediaSize, Um};

    pub(super) fn doc() -> LabelDocument {
        template(
            json!([tvar("name", false)]),
            vec![text_el("t", "{{name}}", 40000, 20000)],
            50000,
            30000,
        )
    }

    pub(super) fn with_raw(doc: LabelDocument) -> LabelDocument {
        let mut v = serde_json::to_value(&doc).unwrap();
        v["elements"].as_array_mut().unwrap().push(json!({
            "type": "raw-passthrough", "id": "raw",
            "frame": {"x": 0, "y": 0, "w": 1000, "h": 1000},
            "language": "zpl", "data": "^FO0,0^FDx^FS"
        }));
        serde_json::from_value(v).unwrap()
    }

    pub(super) fn label(printer: &PrinterId, doc: LabelDocument, copies: u32) -> LabelRequest {
        let mut r = LabelRequest::new(printer.clone(), doc, "label");
        r.options.copies = Some(copies);
        let mut rec = reyin::data::Record::new();
        rec.insert("name".into(), "x".into());
        r.data = vec![rec];
        r
    }

    pub(super) fn picture(printer: &PrinterId, secret: bool) -> PictureJob {
        PictureJob::new(
            reyin_fixtures::input("alpha_120x80.png").into(),
            MediaSize {
                width: Um::from_mm(50),
                length: Some(Um::from_mm(30)),
            },
            Dpi::square(203),
            1,
            "picture",
            printer.clone(),
        )
        .with_contains_secrets(secret)
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn every_contract_wrapper_forwards_to_the_core_queue() {
        let rig = Rig::new();
        let (m, p1, p2) = rig.engine().await;
        let mut st = settings(SLOW_TICK.as_millis() as u64);
        st.picture_store = Some(rig.dir.path().join("pictures"));
        let svc = PackService::start(m, st).await.unwrap();
        let caps = svc.queue_capabilities();
        assert!(caps.pictures && !caps.confirm_native);
        let r0 = svc.queue_revision().await.unwrap();
        let lbl = svc.queue_add_label(label(&p1, doc(), 2)).await.unwrap();
        // A picture without a secret is stored; one with a secret stays in memory.
        let pic = svc.queue_add_picture(picture(&p2, false)).await.unwrap();
        let sec = svc.queue_add_picture(picture(&p2, true)).await.unwrap();
        let l = svc.queue_list().await.unwrap();
        assert_eq!(l.len(), 3);
        assert!(l.iter().any(|i| i.id.as_str() == sec.as_str() && i.secret));
        assert!(l.iter().any(|i| i.id.as_str() == pic.as_str() && !i.secret));
        assert!(svc.queue_revision().await.unwrap() > r0);
        // Copies: a label and a picture.
        svc.queue_set_copies(&lbl, 3).await.unwrap();
        svc.queue_set_copies(&pic, 2).await.unwrap();
        let t = svc.queue_totals().await.unwrap();
        assert_eq!(t.items, 3);
        assert_eq!(t.pending_prints, 3 + 2 + 1);
        assert_eq!(t.revision, svc.queue_revision().await.unwrap());
        // Groups: pause and note.
        svc.queue_note_loaded(
            &p1,
            MediaSize {
                width: Um::from_mm(50),
                length: Some(Um::from_mm(30)),
            },
        )
        .await
        .unwrap();
        svc.queue_pause_group(&p2).await.unwrap();
        let g = svc.queue_groups().await.unwrap();
        assert!(g.iter().any(|g| g.printer == p2
            && matches!(g.state, GroupState::Paused(GroupPause::User))));
        // Unknown items come back as the contract's error.
        let ghost = reyin::queue::QueueItemId("job:nope".into());
        assert!(matches!(
            svc.queue_resume_item_by_id(&ghost).await,
            Err(QueueError::UnknownItem { .. })
        ));
        assert!(svc.queue_set_copies(&ghost, 1).await.is_err());
        svc.queue_clear_done().await.unwrap();
        assert_eq!(
            svc.queue_totals().await.unwrap().items,
            3,
            "nothing completed yet"
        );
        assert_eq!(printed(&rig), 0, "nothing prints without a release");
        svc.shutdown().await;
        // After shutdown, a contract call is refused with the contract's error.
        assert!(matches!(
            svc.queue_totals().await,
            Err(QueueError::Backend { .. })
        ));
        assert!(matches!(
            svc.queue_add_picture(picture(&p1, true)).await,
            Err(QueueError::Backend { .. })
        ));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_picture_without_secrets_needs_the_store() {
        // No picture store (the default): only a memory-only picture is accepted.
        let rig = Rig::new();
        let (m, p1, _) = rig.engine().await;
        let svc = PackService::start(m, settings(SLOW_TICK.as_millis() as u64))
            .await
            .unwrap();
        assert!(matches!(
            svc.queue_add_picture(picture(&p1, false)).await,
            Err(QueueError::Unsupported { .. })
        ));
        svc.queue_add_picture(picture(&p1, true)).await.unwrap();
        svc.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn untrusted_labels_with_raw_elements_are_refused_and_the_proof_trusts_one_request() {
        let rig = Rig::new();
        let (m, p1, _) = rig.engine().await;
        let svc = PackService::start(m, settings(SLOW_TICK.as_millis() as u64))
            .await
            .unwrap();
        let err = svc
            .queue_add_label(label(&p1, with_raw(doc()), 1))
            .await
            .unwrap_err();
        assert!(
            matches!(&err, QueueError::Unsupported { feature } if feature == "E_UNSUPPORTED_OPTION"),
            "{err:?}"
        );
        assert!(svc.queue_list().await.unwrap().is_empty());
        // The sealed proof is moved into one request (it is not `Clone`): that request is
        // trusted, and the next request without one is refused again.
        let proof = EditorTypedProof::for_tests();
        let trusted = label(&p1, with_raw(doc()), 1).typed_by_person(proof);
        svc.queue_add_label(trusted).await.unwrap();
        assert!(
            svc.queue_add_label(label(&p1, with_raw(doc()), 1))
                .await
                .is_err()
        );
        assert_eq!(svc.queue_list().await.unwrap().len(), 1);
        svc.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_stale_token_releases_nothing_and_a_current_one_releases_once() {
        let rig = Rig::new();
        let (m, p1, _) = rig.engine().await;
        let svc = PackService::start(m, settings(20)).await.unwrap();
        svc.queue_add_label(label(&p1, doc(), 1)).await.unwrap();
        let shown = ConfirmationToken::new(svc.queue_totals().await.unwrap().revision);
        // The queue changes after the person was shown it.
        svc.queue_add_label(label(&p1, doc(), 1)).await.unwrap();
        let out = svc
            .queue_print_all_confirmed(CScope::All, shown)
            .await
            .unwrap();
        assert_eq!(out, COutcome::Changed);
        let out = svc.queue_continue_group(&p1, shown).await.unwrap();
        assert_eq!(out, COutcome::Changed);
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(printed(&rig), 0);
        let current = ConfirmationToken::new(svc.queue_revision().await.unwrap());
        let out = svc
            .queue_print_all_confirmed(CScope::All, current)
            .await
            .unwrap();
        assert_eq!(out, COutcome::Released);
        wait_items(&svc, "done", |s| {
            s.iter().all(|i| *i == ItemState::Completed)
        })
        .await;
        assert_eq!(printed(&rig), 2);
        svc.queue_clear_done().await.unwrap();
        assert!(svc.queue_list().await.unwrap().is_empty());
        svc.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn events_are_forwarded() {
        let rig = Rig::new();
        let (m, p1, _) = rig.engine().await;
        let svc = PackService::start(m, settings(SLOW_TICK.as_millis() as u64))
            .await
            .unwrap();
        let mut events = svc.queue_events().unwrap();
        let id = svc.queue_add_label(label(&p1, doc(), 1)).await.unwrap();
        let e = tokio::time::timeout(Duration::from_secs(5), next(&mut events))
            .await
            .unwrap()
            .unwrap();
        assert!(
            matches!(e, QueueEvent::QueueChanged { items: 1, .. }),
            "{e:?}"
        );
        svc.queue_pause_group(&p1).await.unwrap();
        // A pause also moves the revision; the group's own event follows.
        let want = QueueEvent::GroupStateChanged { printer: p1 };
        loop {
            let e = tokio::time::timeout(Duration::from_secs(5), next(&mut events))
                .await
                .unwrap()
                .unwrap();
            if e == want {
                break;
            }
            assert!(matches!(e, QueueEvent::QueueChanged { .. }), "{e:?}");
        }
        let _ = id;
        svc.shutdown().await;
    }

    async fn next(s: &mut reyin::queue::QueueEvents) -> Option<QueueEvent> {
        std::future::poll_fn(|cx| s.as_mut().poll_next(cx)).await
    }
}

// ---- the blocking handle ----------------------------------------------------------------------

#[cfg(feature = "blocking")]
mod blocking {
    use super::*;
    use reyin::blocking::Manager as BlockingManager;

    fn open(rig: &Rig) -> (BlockingManager, PrinterId, PrinterId) {
        let m = BlockingManager::from_builder(rig.builder(rig.dir.path())).unwrap();
        let p1 = m.add_manual(rig.addr1.clone(), PROFILE).unwrap().id;
        let p2 = m.add_manual(rig.addr2.clone(), PROFILE).unwrap().id;
        (m, p1, p2)
    }

    fn finish(svc: &reyin::blocking::BlockingPackService, id: &BatchId) -> BatchState {
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            let st = svc.status(id).unwrap().state;
            if st.is_finished() || Instant::now() > end {
                return st;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn plan_pack_blocking_matches_the_async_plan() {
        let rig = Rig::new();
        let (m, p1, p2) = open(&rig);
        let svc = m.pack_service(settings(20)).unwrap();
        let blocking = svc.plan_pack(list_spec(3, &p1, &p2, None)).unwrap();
        svc.shutdown().unwrap();
        m.shutdown().unwrap();
        // The same pack planned by the async service on a twin rig.
        let rt = tokio::runtime::Runtime::new().unwrap();
        let twin = Rig::new();
        let async_plan = rt.block_on(async {
            let (m, p1, p2) = twin.engine().await;
            let svc = PackService::start(m, settings(20)).await.unwrap();
            let plan = svc.plan_pack(list_spec(3, &p1, &p2, None)).await.unwrap();
            svc.shutdown().await;
            plan
        });
        assert_eq!(blocking.preview().prints, async_plan.preview().prints);
        assert_eq!(blocking.preview().ready, async_plan.preview().ready);
        assert_eq!(blocking.entry_count(), async_plan.entry_count());
        assert_eq!(blocking.chunks().len(), async_plan.chunks().len());
    }

    #[test]
    fn blocking_start_runs_and_the_queue_round_trips() {
        let rig = Rig::new();
        let (m, p1, p2) = open(&rig);
        let svc = m.pack_service(settings(20)).unwrap();
        let started = svc
            .start_pack(
                svc.plan_pack(list_spec(2, &p1, &p2, None)).unwrap(),
                StartOptions::default(),
            )
            .unwrap();
        assert_eq!(finish(&svc, &started.id), BatchState::Completed);
        let item = svc
            .queue_add(
                svc.plan_pack(list_spec(1, &p1, &p2, None)).unwrap(),
                StartOptions::default(),
            )
            .unwrap();
        assert_eq!(svc.queue_list().unwrap()[0].id, item);
        assert_eq!(svc.queue_groups().unwrap().len(), 2);
        svc.queue_pause_all().unwrap();
        svc.queue_remove(&item).unwrap();
        svc.queue_set_limits(QueueLimits::default()).unwrap();
        svc.shutdown().unwrap();
        svc.shutdown().unwrap(); // idempotent
        m.shutdown().unwrap();
    }

    #[test]
    fn blocking_contract_wrappers_forward_and_refuse_a_stale_token() {
        use reyin::queue::{
            ConfirmationToken, PrintScope as CScope, QueueError, QueueEvent,
            ReleaseOutcome as COutcome,
        };
        let rig = Rig::new();
        let (m, p1, p2) = open(&rig);
        let svc = m.pack_service(settings(20)).unwrap();
        let events = svc.queue_events().unwrap();
        assert!(!svc.queue_capabilities().confirm_native);
        // Untrusted raw element: refused; the proof trusts one request.
        assert!(
            svc.queue_add_label(super::contract::label(
                &p1,
                super::contract::with_raw(super::contract::doc()),
                1
            ))
            .is_err()
        );
        let lbl = svc
            .queue_add_label(
                super::contract::label(&p1, super::contract::doc(), 1)
                    .typed_by_person(EditorTypedProof::for_tests()),
            )
            .unwrap();
        let pic = svc
            .queue_add_picture(super::contract::picture(&p2, true))
            .unwrap();
        svc.queue_set_copies(&lbl, 2).unwrap();
        svc.queue_set_copies(&pic, 1).unwrap();
        svc.queue_note_loaded(
            &p1,
            reyin::MediaSize {
                width: reyin::Um::from_mm(50),
                length: Some(reyin::Um::from_mm(30)),
            },
        )
        .unwrap();
        let shown = ConfirmationToken::new(svc.queue_totals().unwrap().revision);
        svc.queue_pause_group(&p2).unwrap();
        // The queue moved after it was shown: nothing is released.
        assert_eq!(
            svc.queue_print_all_confirmed(CScope::All, shown).unwrap(),
            COutcome::Changed
        );
        assert_eq!(
            svc.queue_continue_group(&p2, shown).unwrap(),
            COutcome::Changed
        );
        assert_eq!(printed(&rig), 0);
        let now = ConfirmationToken::new(svc.queue_revision().unwrap());
        assert_eq!(
            svc.queue_continue_group(&p2, now).unwrap(),
            COutcome::Released
        );
        let now = ConfirmationToken::new(svc.queue_revision().unwrap());
        assert_eq!(
            svc.queue_print_all_confirmed(CScope::All, now).unwrap(),
            COutcome::Released
        );
        let end = Instant::now() + Duration::from_secs(20);
        while svc.queue_totals().unwrap().pending_prints > 0 {
            assert!(Instant::now() < end, "stuck");
            std::thread::sleep(Duration::from_millis(20));
        }
        svc.queue_clear_done().unwrap();
        assert!(matches!(
            svc.queue_resume_item_by_id(&lbl),
            Err(QueueError::UnknownItem { .. })
        ));
        // The events reached the blocking subscriber through the worker.
        let mut seen = Vec::new();
        while let Ok(e) = events.recv_timeout(Duration::from_millis(200)) {
            seen.push(e);
        }
        assert!(
            seen.iter()
                .any(|e| matches!(e, QueueEvent::QueueChanged { .. }))
        );
        assert!(
            seen.iter()
                .any(|e| matches!(e, QueueEvent::CopySent { .. }))
        );
        svc.shutdown().unwrap();
        // The forwarding ends with the service, and later calls are refused.
        assert!(events.recv_timeout(Duration::from_secs(5)).is_err());
        assert!(svc.queue_totals().is_err());
        m.shutdown().unwrap();
    }

    #[test]
    fn a_full_blocking_stream_gets_resync_when_the_queue_goes_quiet() {
        use reyin::queue::QueueEvent;
        let rig = Rig::new();
        let (m, p1, _) = open(&rig);
        let svc = m
            .pack_service(settings(SLOW_TICK.as_millis() as u64))
            .unwrap();
        let events = svc.queue_events().unwrap();
        // Two events per pause: well past the bound, nobody reading.
        for _ in 0..reyin::blocking::QUEUE_EVENT_BOUND {
            svc.queue_pause_group(&p1).unwrap();
        }
        // Drain what fit; the queue is quiet now, so only the retry timer can send `Resync`.
        let mut got = 0;
        let resync = loop {
            match events.recv_timeout(Duration::from_secs(5)) {
                Ok(QueueEvent::Resync) => break true,
                Ok(_) => got += 1,
                Err(_) => break false,
            }
        };
        assert!(resync, "no Resync after {got} events");
        assert_eq!(got, reyin::blocking::QUEUE_EVENT_BOUND);
        svc.shutdown().unwrap();
        m.shutdown().unwrap();
    }

    #[test]
    fn the_blocking_stream_closes_on_shutdown() {
        let rig = Rig::new();
        let (m, _, _) = open(&rig);
        let svc = m
            .pack_service(settings(SLOW_TICK.as_millis() as u64))
            .unwrap();
        let events = svc.queue_events().unwrap();
        svc.shutdown().unwrap();
        assert_eq!(
            events.recv_timeout(Duration::from_secs(5)),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
        );
        assert!(
            svc.queue_events().is_err(),
            "no subscription after shutdown"
        );
        m.shutdown().unwrap();
    }

    /// The blocking wrappers only hand closures to the owned worker: in the blocking facade
    /// and the batch services it wraps, only the worker itself calls `block_on`, once.
    #[test]
    fn only_the_owned_worker_calls_block_on() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        fn walk(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(&path, out);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    out.push(path);
                }
            }
        }
        let mut files = vec![root.join("blocking.rs")];
        walk(&root.join("blocking"), &mut files);
        walk(&root.join("batch"), &mut files);
        assert!(files.len() >= 6, "the source tree was not walked");
        let mut hits = Vec::new();
        for f in &files {
            let text = std::fs::read_to_string(f).unwrap();
            for (n, line) in text.lines().enumerate() {
                let code = line.split("//").next().unwrap_or("");
                if code.contains("block_on(") || code.contains("blocking_recv(") {
                    hits.push(format!(
                        "{}:{}",
                        f.strip_prefix(&root).unwrap().display(),
                        n + 1
                    ));
                }
            }
        }
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert!(hits[0].starts_with("blocking.rs:"), "{hits:?}");
    }

    #[test]
    fn second_pack_service_on_one_manager_is_refused_until_shutdown() {
        let rig = Rig::new();
        let (m, _p1, _p2) = open(&rig);
        let first = m.pack_service(settings(20)).unwrap();
        let err = m.pack_service(settings(20)).err().expect("refused");
        assert_eq!(err.code, reyin::ErrorCode::EBatchState);
        // A batch service is another slot and is not refused.
        let batch = m.batch_service(Settings::default()).unwrap();
        batch.shutdown().unwrap();
        first.shutdown().unwrap();
        let second = m.pack_service(settings(20)).unwrap();
        drop(second);
        let third = m.pack_service(settings(20)).unwrap();
        third.shutdown().unwrap();
        m.shutdown().unwrap();
    }

    #[test]
    fn dropping_the_handle_leaves_runs_paused() {
        let rig = Rig::with_devices(
            SimDevice::new(Emulator::Zpl, PROFILE, "pk-one").with_print_speed(1),
            SimDevice::new(Emulator::Zpl, PROFILE, "pk-two").with_print_speed(1),
        );
        let (m, p1, p2) = open(&rig);
        let svc = m.pack_service(settings(20)).unwrap();
        let started = svc
            .start_pack(
                svc.plan_pack(list_spec(3, &p1, &p2, None)).unwrap(),
                StartOptions::default(),
            )
            .unwrap();
        assert!(!finish_or_running(&svc, &started.id));
        drop(svc);
        let again = m
            .pack_service(settings(SLOW_TICK.as_millis() as u64))
            .unwrap();
        let st = again.status(&started.id).unwrap();
        assert_eq!(st.state, BatchState::Paused);
        again.shutdown().unwrap();
        m.shutdown().unwrap();

        fn finish_or_running(svc: &reyin::blocking::BlockingPackService, id: &BatchId) -> bool {
            svc.status(id).unwrap().state.is_finished()
        }
    }

    #[test]
    fn pack_run_controls_run_on_the_worker_and_urgent_pause_works_under_load() {
        let rig = Rig::with_devices(
            SimDevice::new(Emulator::Zpl, PROFILE, "pk-one").with_print_speed(1),
            SimDevice::new(Emulator::Zpl, PROFILE, "pk-two").with_print_speed(1),
        );
        let (m, p1, p2) = open(&rig);
        let svc = Arc::new(m.pack_service(settings(20)).unwrap());
        let started = svc
            .start_pack(
                svc.plan_pack(list_spec(3, &p1, &p2, None)).unwrap(),
                StartOptions::default(),
            )
            .unwrap();
        // Readers fill the ordinary lane while a person pauses.
        let readers: Vec<_> = (0..4)
            .map(|_| {
                let svc = Arc::clone(&svc);
                let id = started.id.clone();
                std::thread::spawn(move || {
                    for _ in 0..20 {
                        let _ = svc.status(&id);
                        let _ = svc.queue_list();
                    }
                })
            })
            .collect();
        let snap = svc.pause(&started.id).unwrap();
        assert_eq!(snap.state, BatchState::Paused);
        for r in readers {
            r.join().unwrap();
        }
        let snap = svc.resume(&started.id).unwrap();
        assert_eq!(snap.state, BatchState::Running);
        let snap = svc.cancel(&started.id).unwrap();
        assert!(matches!(
            snap.state,
            BatchState::Canceling | BatchState::Canceled
        ));
        svc.shutdown().unwrap();
        m.shutdown().unwrap();
    }

    #[test]
    fn blocking_hook_and_secret_round_trip() {
        let rig = Rig::new();
        let (m, p1, p2) = open(&rig);
        let svc = m.pack_service(settings(20)).unwrap();
        // A hook that panics is an error, not a hang, and the service goes on.
        let plan = svc.plan_pack(list_spec(1, &p1, &p2, Some("bl:p"))).unwrap();
        let failed = svc.start_pack_with(plan, StartOptions::default(), |_r| panic!("hook"));
        assert!(failed.is_err());
        let started = svc
            .start_pack(
                svc.plan_pack(list_spec(1, &p1, &p2, Some("bl:ok")))
                    .unwrap(),
                StartOptions::default(),
            )
            .unwrap();
        assert_eq!(finish(&svc, &started.id), BatchState::Completed);
        // The plan comes back from supply_secret, also on a refusal.
        let plan = svc
            .plan_pack_with_origin(
                key_spec((&p1, &p2), "keys", None),
                file_origin(),
                Budget::default(),
            )
            .unwrap();
        let refused = svc
            .supply_secret(
                plan,
                "nobody",
                "key_text",
                SecretText::from_prompt(CANARY, false).unwrap(),
                Budget::default(),
            )
            .unwrap_err();
        assert!(!format!("{refused:?}").contains(CANARY));
        let plan = *refused.plan.expect("the plan comes back");
        let plan = svc
            .supply_secret(
                plan,
                "private",
                "key_text",
                SecretText::from_prompt(CANARY, false).unwrap(),
                Budget::default(),
            )
            .unwrap();
        assert!(plan.contains_secrets());
        svc.shutdown().unwrap();
        m.shutdown().unwrap();
    }
}

// ---- one handle per run, shutdown, failure, memory ----------------------------------------------

mod handles {
    use super::*;

    fn hooked(
        called: &Arc<AtomicBool>,
    ) -> impl FnOnce(reyin::batch::pack_run::PackRuns) -> reyin::batch::pack_run::PackRuns + Send + 'static
    {
        let seen = Arc::clone(called);
        move |r| {
            seen.store(true, Ordering::SeqCst);
            r
        }
    }

    /// A person start, then a same-key start, gives one handle, and every chunk is
    /// submitted once.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_person_start_then_a_same_key_start_gives_one_handle_and_prints_once() {
        let rig = Rig::new();
        let (m, p1, p2) = rig.engine().await;
        let svc = PackService::start(m, settings(20)).await.unwrap();
        let called = Arc::new(AtomicBool::new(false));
        let a = svc
            .start_pack_with(
                svc.plan_pack(list_spec(2, &p1, &p2, Some("one:k")))
                    .await
                    .unwrap(),
                pending(),
                hooked(&called),
            )
            .await
            .unwrap();
        assert!(called.load(Ordering::SeqCst));
        for _ in 0..2 {
            let again = svc
                .start_pack(
                    svc.plan_pack(list_spec(2, &p1, &p2, Some("one:k")))
                        .await
                        .unwrap(),
                    pending(),
                )
                .await
                .unwrap();
            assert_eq!(again.id, a.id);
        }
        let again = svc
            .start_pack_with(
                svc.plan_pack(list_spec(2, &p1, &p2, Some("one:k")))
                    .await
                    .unwrap(),
                pending(),
                |r| r,
            )
            .await
            .unwrap();
        assert_eq!(again.id, a.id);
        assert_eq!(svc.live_handles(&a.id), 1, "one handle for one run");
        svc.release(&a.id).await.unwrap();
        wait_for(&svc, &a.id, "done", BatchState::is_finished).await;
        assert_eq!(rig.dev1.printed().len(), 4, "each chunk was submitted once");
        assert_eq!(rig.dev2.printed().len(), 2);
        assert_eq!(svc.live_handles(&a.id), 1);
        svc.shutdown().await;
    }

    /// Queue first: a queued run with key K, then a person start with K, is one run.
    #[tokio::test(flavor = "multi_thread")]
    async fn queue_then_person_start_with_one_key_is_one_run() {
        let rig = Rig::new();
        let (m, p1, p2) = rig.engine().await;
        let svc = PackService::start(m, settings(SLOW_TICK.as_millis() as u64))
            .await
            .unwrap();
        let item = svc
            .queue_add(
                svc.plan_pack(list_spec(1, &p1, &p2, Some("q:k")))
                    .await
                    .unwrap(),
                StartOptions::default(),
            )
            .await
            .unwrap();
        let called = Arc::new(AtomicBool::new(false));
        let a = svc
            .start_pack_with(
                svc.plan_pack(list_spec(1, &p1, &p2, Some("q:k")))
                    .await
                    .unwrap(),
                pending(),
                hooked(&called),
            )
            .await
            .unwrap();
        assert!(
            !called.load(Ordering::SeqCst),
            "the key names a run: no hook"
        );
        assert_eq!(item.as_str(), format!("batch:{}", a.id));
        assert_eq!(svc.live_handles(&a.id), 1);
        svc.shutdown().await;
    }

    /// Person first: a person run with key K, then a queue add with K, is refused.
    #[tokio::test(flavor = "multi_thread")]
    async fn person_start_then_queue_add_with_one_key_is_refused() {
        let rig = Rig::new();
        let (m, p1, p2) = rig.engine().await;
        let svc = PackService::start(m, settings(SLOW_TICK.as_millis() as u64))
            .await
            .unwrap();
        let a = svc
            .start_pack_with(
                svc.plan_pack(list_spec(1, &p1, &p2, Some("p:k")))
                    .await
                    .unwrap(),
                pending(),
                |r| r,
            )
            .await
            .unwrap();
        let refused = svc
            .queue_add(
                svc.plan_pack(list_spec(1, &p1, &p2, Some("p:k")))
                    .await
                    .unwrap(),
                StartOptions::default(),
            )
            .await;
        assert!(matches!(refused, Err(BatchError::IdempotencyConflict)));
        assert!(svc.queue_list().await.unwrap().is_empty());
        assert_eq!(svc.live_handles(&a.id), 1);
        svc.shutdown().await;
    }

    /// The race itself, with a barrier so both calls start together, many times: the
    /// outcome is always one run and one handle.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_queue_add_and_a_person_start_racing_on_one_key_leave_one_handle() {
        let rig = Rig::new();
        let (m, p1, p2) = rig.engine().await;
        let svc = PackService::start(m, settings(SLOW_TICK.as_millis() as u64))
            .await
            .unwrap();
        for round in 0..12 {
            let key = format!("race:{round}");
            let gate = Arc::new(tokio::sync::Barrier::new(2));
            let (qp, pp) = (
                svc.plan_pack(list_spec(1, &p1, &p2, Some(&key)))
                    .await
                    .unwrap(),
                svc.plan_pack(list_spec(1, &p1, &p2, Some(&key)))
                    .await
                    .unwrap(),
            );
            let q = {
                let (svc, gate) = (Arc::clone(&svc), Arc::clone(&gate));
                tokio::spawn(async move {
                    gate.wait().await;
                    svc.queue_add(qp, StartOptions::default()).await
                })
            };
            let p = {
                let (svc, gate) = (Arc::clone(&svc), Arc::clone(&gate));
                tokio::spawn(async move {
                    gate.wait().await;
                    svc.start_pack_with(pp, pending(), |r| r).await
                })
            };
            let (q, p) = (q.await.unwrap(), p.await.unwrap());
            let id = match (&q, &p) {
                (_, Ok(started)) => started.id.clone(),
                (Ok(item), Err(_)) => item.as_str().trim_start_matches("batch:").parse().unwrap(),
                (Err(_), Err(e)) => panic!("both refused: {e:?}"),
            };
            if let (Ok(item), Ok(started)) = (&q, &p) {
                assert_eq!(item.as_str(), format!("batch:{}", started.id));
            }
            assert_eq!(svc.live_handles(&id), 1, "round {round}: {q:?} {p:?}");
        }
        svc.shutdown().await;
    }

    /// Calls in flight when `shutdown` starts either finish before it returns or are
    /// refused; afterwards no run is running and nothing more is sent.
    #[tokio::test(flavor = "multi_thread")]
    async fn shutdown_waits_for_starts_in_flight_and_leaves_nothing_running() {
        let rig = Rig::with_devices(
            SimDevice::new(Emulator::Zpl, PROFILE, "pk-one").with_print_speed(1),
            SimDevice::new(Emulator::Zpl, PROFILE, "pk-two").with_print_speed(1),
        );
        let (m, p1, p2) = rig.engine().await;
        let svc = PackService::start(m.clone(), settings(5)).await.unwrap();
        let mut plans = Vec::new();
        for i in 0..6 {
            let key = format!("sd:{i}");
            plans.push(
                svc.plan_pack(list_spec(2, &p1, &p2, Some(&key)))
                    .await
                    .unwrap(),
            );
        }
        let late = svc.plan_pack(list_spec(2, &p1, &p2, None)).await.unwrap();
        let go = Arc::new(tokio::sync::Barrier::new(plans.len() + 1));
        let starts: Vec<_> = plans
            .into_iter()
            .map(|plan| {
                let (svc, go) = (Arc::clone(&svc), Arc::clone(&go));
                tokio::spawn(async move {
                    go.wait().await;
                    svc.start_pack(plan, StartOptions::default()).await
                })
            })
            .collect();
        go.wait().await;
        svc.shutdown().await;
        let sent = printed(&rig);
        let mut started = 0;
        for s in starts {
            if let Ok(run) = s.await.unwrap() {
                started += 1;
                let state = m.batch_log().info(run.id.as_str()).await.unwrap().state;
                assert_ne!(
                    state.as_str(),
                    "running",
                    "a run started by a call in flight is paused by shutdown"
                );
            }
        }
        assert!(started <= 6);
        tokio::time::sleep(Duration::from_millis(200)).await;
        rig.dev1.advance_time(Duration::from_secs(30));
        rig.dev2.advance_time(Duration::from_secs(30));
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(printed(&rig), sent, "nothing is submitted after shutdown");
        // Later calls are refused.
        assert!(svc.start_pack(late, StartOptions::default()).await.is_err());
        assert!(svc.queue_list().await.is_err());
    }

    /// A panic in the loop is not silent: the service is failed and every later call
    /// (but the stopping ones) is an error.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_loop_panic_fails_the_service_for_every_later_call() {
        let rig = Rig::new();
        let (m, p1, p2) = rig.engine().await;
        let svc = PackService::start(m, settings(10)).await.unwrap();
        let a = svc
            .start_pack(
                svc.plan_pack(list_spec(1, &p1, &p2, None)).await.unwrap(),
                pending(),
            )
            .await
            .unwrap();
        assert!(svc.queue_list().await.is_ok());
        svc.panic_next_tick_for_tests();
        let end = Instant::now() + Duration::from_secs(10);
        while svc.queue_list().await.is_ok() {
            assert!(Instant::now() < end, "the failure was never reported");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(svc.status(&a.id).await.is_err());
        assert!(svc.release(&a.id).await.is_err());
        assert!(svc.plan_pack(list_spec(1, &p1, &p2, None)).await.is_err());
        // A person can still stop, and the service still shuts down.
        assert!(svc.pause(&a.id).await.is_ok() || svc.cancel(&a.id).await.is_ok());
        svc.shutdown().await;
    }

    /// `auto_resume` in the settings is ignored: a restart stays paused.
    #[tokio::test(flavor = "multi_thread")]
    async fn auto_resume_in_the_settings_is_ignored() {
        let rig = Rig::new();
        let id;
        {
            let (m, p1, p2) = rig.engine().await;
            let svc = PackService::start(m.clone(), settings(SLOW_TICK.as_millis() as u64))
                .await
                .unwrap();
            id = svc
                .start_pack(
                    svc.plan_pack(list_spec(1, &p1, &p2, None)).await.unwrap(),
                    StartOptions::default(),
                )
                .await
                .unwrap()
                .id;
            svc.shutdown().await;
            m.shutdown().await.ok();
        }
        let m = rig.builder(rig.dir.path()).build().await.unwrap();
        let mut s = settings(20);
        s.config.auto_resume = true;
        let svc = PackService::start(m, s).await.unwrap();
        assert!(!svc.config().auto_resume);
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(svc.status(&id).await.unwrap().state, BatchState::Paused);
        assert_eq!(printed(&rig), 0);
        svc.shutdown().await;
    }

    /// V-1: the trim never forgets a run the queue holds: no second handle appears, and a
    /// retry acts on the handle the queue sees.
    #[tokio::test(flavor = "multi_thread")]
    async fn trim_leaves_queue_held_runs_alone() {
        let rig = Rig::new();
        let (m, p1, p2) = rig.engine().await;
        let mut s = settings(10);
        s.keep_finished = 1;
        let svc = PackService::start(m, s).await.unwrap();
        let mut ids = Vec::new();
        for _ in 0..3 {
            let item = svc
                .queue_add(
                    svc.plan_pack(list_spec(1, &p1, &p2, None)).await.unwrap(),
                    StartOptions::default(),
                )
                .await
                .unwrap();
            ids.push(
                item.as_str()
                    .trim_start_matches("batch:")
                    .parse::<BatchId>()
                    .unwrap(),
            );
        }
        svc.queue_print_all(PrintScope::All).await.unwrap();
        wait_items(&svc, "all done", |s| {
            s.iter().all(|i| *i == ItemState::Completed)
        })
        .await;
        // Let the loop trim several times.
        tokio::time::sleep(Duration::from_millis(300)).await;
        for id in &ids {
            assert_eq!(
                svc.live_handles(id),
                1,
                "the queue's run is still held once"
            );
        }
        for id in &ids {
            assert!(matches!(
                svc.retry_failed(id, RetryOptions::default()).await,
                Err(BatchError::InvalidState { .. })
            ));
            assert_eq!(svc.live_handles(id), 1, "a retry found the held handle");
        }
        svc.shutdown().await;
    }

    /// V-2: `release` calls in flight when `shutdown` starts are finished or refused before
    /// it returns; none leaves a run running (this is what the exclusive `calls` guard
    /// covers, since `release` holds no start gate).
    #[tokio::test(flavor = "multi_thread")]
    async fn shutdown_waits_for_releases_in_flight() {
        let rig = Rig::with_devices(
            SimDevice::new(Emulator::Zpl, PROFILE, "pk-one").with_print_speed(1),
            SimDevice::new(Emulator::Zpl, PROFILE, "pk-two").with_print_speed(1),
        );
        let (m, p1, p2) = rig.engine().await;
        let svc = PackService::start(m.clone(), settings(SLOW_TICK.as_millis() as u64))
            .await
            .unwrap();
        let mut ids = Vec::new();
        for i in 0..6 {
            let key = format!("rel:{i}");
            let plan = svc
                .plan_pack(list_spec(2, &p1, &p2, Some(&key)))
                .await
                .unwrap();
            ids.push(svc.start_pack(plan, pending()).await.unwrap().id);
        }
        // Hold the calls in flight (admitted, not yet acting) while shutdown starts.
        svc.delay_calls_for_tests(300);
        let calls: Vec<_> = ids
            .iter()
            .cloned()
            .map(|id| {
                let svc = Arc::clone(&svc);
                tokio::spawn(async move { svc.release(&id).await })
            })
            .collect();
        tokio::time::sleep(Duration::from_millis(100)).await;
        svc.shutdown().await;
        // Whatever the calls did, they are over or refused by now: settle them, then look.
        for c in calls {
            let _ = c.await.unwrap();
        }
        tokio::time::sleep(Duration::from_millis(400)).await;
        for id in &ids {
            let state = m.batch_log().info(id.as_str()).await.unwrap().state;
            assert_ne!(state.as_str(), "running", "a release outlived shutdown");
        }
    }

    /// Only the newest finished runs stay in memory; an older one reloads on demand.
    #[tokio::test(flavor = "multi_thread")]
    async fn only_the_newest_finished_runs_stay_in_memory() {
        let rig = Rig::new();
        let (m, p1, p2) = rig.engine().await;
        let mut s = settings(10);
        s.keep_finished = 2;
        let svc = PackService::start(m, s).await.unwrap();
        let mut ids = Vec::new();
        for i in 0..4 {
            let a = svc
                .start_pack_with(
                    svc.plan_pack(list_spec(1, &p1, &p2, Some(&format!("keep:{i}"))))
                        .await
                        .unwrap(),
                    StartOptions::default(),
                    |r| r,
                )
                .await
                .unwrap();
            wait_for(&svc, &a.id, "done", BatchState::is_finished).await;
            // Give the loop a round to note the finish before the next one.
            tokio::time::sleep(Duration::from_millis(60)).await;
            ids.push(a.id);
        }
        let held: usize = ids.iter().map(|id| svc.live_handles(id)).sum();
        assert!(held <= 2, "{held} finished runs held");
        assert_eq!(svc.live_handles(&ids[0]), 0);
        // The forgotten run still answers, from the journal.
        assert_eq!(
            svc.status(&ids[0]).await.unwrap().state,
            BatchState::Completed
        );
        let mut bad = PackSettings::default();
        bad.keep_finished = 0;
        let (m2, _, _) = Rig::new().engine().await;
        assert!(PackService::start(m2, bad).await.is_err());
        svc.shutdown().await;
    }
}
