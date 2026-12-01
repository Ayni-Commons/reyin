//! Scenarios in which the real flow engine and the real hand-off run over the SQLite stores:
//! a delivery the listener made durable, a restart, a busy engine, a crash after the claim.
//! The flow here is a minimal webhook flow; no step runs (intake is what is under test).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::future::Future;
use std::path::Path;
use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use reyin_flow::engine::{ActionRegistry, EngineDeps, FlowEngine};
use reyin_flow::testing::{FakeAction, FakeSecrets, ManualClock, SeededRng, block_on};
use reyin_flow::{
    Actor, BoxFuture, Delivery, FlowError, FlowId, FlowStore, RunFilter, RunState, RunStore,
    Timestamp, TriggerEvent, TriggerSink, parse_flow,
};
use reyin_hooks::inbound::{
    Accepted, DeliveryState, DeliveryStore, DropReason, HandOff, RefeedGate, Retention, sweep_gated,
};
use reyin_hooks::testkit::{ctx, delivery};
use reyin_hooks::types::Topic;
use serde_json::json;

use super::*;

fn raw(d: &Path) -> rusqlite::Connection {
    let c = rusqlite::Connection::open(d.join(FILE_NAME)).unwrap();
    c.busy_timeout(Duration::from_secs(5)).unwrap();
    c
}

const START_MS: i64 = 1_700_000_000_000;

fn flow_file(id: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "format": "reyin-flow", "format_version": 1, "id": id,
        "name": "Order labels", "revision": 1,
        "requires": {"connections": [{"alias": "shop", "kind": "shopify"}]},
        "trigger": {"kind": "webhook", "connection": "shop", "topic": "orders/create",
                    "business_key": "trigger.payload.id", "version_key": "trigger.payload.v"},
        "steps": [{"id": "n", "kind": "notify",
                   "params": {"connection": "local", "message": "hi"}}]
    }))
    .unwrap()
}

struct World {
    clock: ManualClock,
    db: Arc<AutomationDb>,
    runs: Arc<SqliteRunStore>,
    deliveries: Arc<SqliteDeliveryStore>,
    engine: Arc<FlowEngine>,
    notify: Arc<FakeAction>,
}

static SEED: AtomicU64 = AtomicU64::new(1);

impl World {
    /// Opens the file as a freshly started process would: new connections, a new engine.
    fn start(dir: &Path, clock: &ManualClock) -> Self {
        Self::start_with(dir, clock, &["order-labels"])
    }

    fn start_with(dir: &Path, clock: &ManualClock, flow_ids: &[&str]) -> Self {
        let db = Arc::new(AutomationDb::open_in(dir).unwrap());
        let runs = Arc::new(SqliteRunStore::new(Arc::clone(&db)));
        let flows = Arc::new(SqliteFlowStore::new(
            Arc::clone(&db),
            Arc::new(clock.clone()),
        ));
        for id in flow_ids {
            let fid = FlowId::parse(id).unwrap();
            if block_on(flows.get(&fid, None)).unwrap().is_none() {
                let def = parse_flow(&flow_file(id)).unwrap();
                block_on(flows.put_revision(def, &Actor::System)).unwrap();
                block_on(flows.set_enabled(&fid, true, &Actor::System)).unwrap();
            }
        }
        let notify = Arc::new(FakeAction::new("notify").idempotent(true));
        let mut reg = ActionRegistry::new();
        assert!(reg.register(notify.clone()));
        // A new seed for every start, so a restarted process does not repeat a run id.
        let engine = Arc::new(FlowEngine::new(EngineDeps::new(
            Arc::new(clock.clone()),
            Arc::new(SeededRng::new(SEED.fetch_add(1, Ordering::SeqCst) * 7919)),
            Arc::new(FakeSecrets::new()),
            reg,
            flows,
            runs.clone(),
        )));
        let deliveries = Arc::new(SqliteDeliveryStore::new(Arc::clone(&db)));
        Self {
            clock: clock.clone(),
            db,
            runs,
            deliveries,
            engine,
            notify,
        }
    }

    /// Polls `f` to the end, moving the manual clock when it waits.
    fn drive<F: Future>(&self, f: F) -> F::Output {
        let mut f = pin!(f);
        let mut cx = Context::from_waker(Waker::noop());
        for _ in 0..500 {
            for _ in 0..200 {
                if let Poll::Ready(v) = f.as_mut().poll(&mut cx) {
                    return v;
                }
            }
            self.clock.advance_to_next();
        }
        panic!("stuck: the future never finished");
    }

    fn receive(&self, order: u32) -> u64 {
        let body = serde_json::to_vec(&json!({"id": order, "v": 1, "sku": "SKU-1"})).unwrap();
        let mut d = delivery(
            "shop",
            &format!("id:{order}"),
            &format!("{order}"),
            &body,
            0,
        );
        d.topic = Topic::parse("orders/create").unwrap();
        match block_on(self.deliveries.accept(d, ctx(0, 100))).unwrap() {
            Accepted::New { row, .. } => row,
            other => panic!("{other:?}"),
        }
    }

    fn run_count(&self) -> usize {
        block_on(self.runs.list_runs(&RunFilter::new()))
            .unwrap()
            .len()
    }

    fn state(&self, row: u64) -> DeliveryState {
        block_on(self.deliveries.get(row))
            .unwrap()
            .unwrap()
            .delivery
            .state
    }

    fn hand_off(&self, sink: Arc<dyn TriggerSink>) -> HandOff {
        HandOff::new(self.deliveries.clone(), sink, Arc::new(self.clock.clone()))
    }
}

/// A sink that refuses the first `busy` events with `Busy`, and for the first `crash_after`
/// events lets the engine claim and then reports an error, as a process that died after the
/// claim never answers.
struct Flaky {
    engine: Arc<FlowEngine>,
    busy: AtomicU32,
    crash_after_claim: AtomicU32,
}

impl Flaky {
    fn new(engine: &Arc<FlowEngine>, busy: u32, crash_after_claim: u32) -> Arc<Self> {
        Arc::new(Self {
            engine: Arc::clone(engine),
            busy: AtomicU32::new(busy),
            crash_after_claim: AtomicU32::new(crash_after_claim),
        })
    }
}

fn take(n: &AtomicU32) -> bool {
    let left = n.load(Ordering::SeqCst);
    if left == 0 {
        return false;
    }
    n.store(left - 1, Ordering::SeqCst);
    true
}

impl TriggerSink for Flaky {
    fn deliver<'a>(
        &'a self,
        event: TriggerEvent,
    ) -> BoxFuture<'a, std::result::Result<Vec<Delivery>, FlowError>> {
        Box::pin(async move {
            if take(&self.busy) {
                return Err(FlowError::Busy { retry_after: None });
            }
            let out = self.engine.submit(event).await;
            if take(&self.crash_after_claim) {
                return Err(FlowError::Busy { retry_after: None });
            }
            out
        })
    }
}

#[test]
fn busy_after_2xx_redelivers_once() {
    let d = tempfile::tempdir().unwrap();
    let clock = ManualClock::new(Timestamp::from_millis(START_MS));
    let w = World::start(d.path(), &clock);
    let row = w.receive(1042);
    // The engine is busy: the row stays pending with its body; nothing was claimed.
    let sink = Flaky::new(&w.engine, 2, 0);
    let h = w.hand_off(sink);
    let r = block_on(h.run_once()).unwrap();
    assert_eq!((r.handed_off, r.deferred), (0, 1));
    assert_eq!(w.state(row), DeliveryState::Pending);
    assert_eq!(w.run_count(), 0);
    assert!(
        block_on(w.deliveries.get(row))
            .unwrap()
            .unwrap()
            .delivery
            .body
            .is_some()
    );
    // A second refusal, then the engine takes it: exactly one run.
    block_on(h.run_once()).unwrap();
    let r = block_on(h.run_once()).unwrap();
    assert_eq!(r.handed_off, 1);
    assert_eq!(w.state(row), DeliveryState::HandedOff);
    assert_eq!(w.run_count(), 1);
    assert!(
        block_on(w.deliveries.get(row))
            .unwrap()
            .unwrap()
            .delivery
            .body
            .is_none()
    );
    // The sender retries after its 2xx: a duplicate of the stored key, no second run.
    let again = block_on(w.deliveries.accept(
        {
            let mut x = delivery("shop", "id:1042", "again", b"{}", 5);
            x.topic = Topic::parse("orders/create").unwrap();
            x
        },
        ctx(5, 100),
    ))
    .unwrap();
    assert!(matches!(again, Accepted::Duplicate { .. }));
    block_on(h.run_once()).unwrap();
    assert_eq!(w.run_count(), 1);
}

#[test]
fn restart_refeeds_pending_exactly_once() {
    let d = tempfile::tempdir().unwrap();
    let clock = ManualClock::new(Timestamp::from_millis(START_MS));
    let rows: Vec<u64> = {
        let w = World::start(d.path(), &clock);
        (1..=3).map(|n| w.receive(n)).collect()
        // The process stops here: three durable rows, no hand-off ran.
    };
    let w = World::start(d.path(), &clock);
    assert_eq!(block_on(w.deliveries.pending_count()).unwrap(), 3);
    let h = w.hand_off(w.engine.clone());
    assert_eq!(block_on(h.run_once()).unwrap().handed_off, 3);
    assert_eq!(w.run_count(), 3);
    for r in &rows {
        assert_eq!(w.state(*r), DeliveryState::HandedOff);
    }
    // Another pass, and another restart, offer nothing and make no run.
    assert_eq!(block_on(h.run_once()).unwrap().handed_off, 0);
    drop(h);
    drop(w);
    let w = World::start(d.path(), &clock);
    let h = w.hand_off(w.engine.clone());
    assert_eq!(block_on(h.run_once()).unwrap().handed_off, 0);
    assert_eq!(w.run_count(), 3);
}

fn terminal_runs(w: &World) -> Vec<RunState> {
    block_on(w.runs.list_runs(&RunFilter::new()))
        .unwrap()
        .into_iter()
        .map(|r| r.state)
        .collect()
}

/// H-1. The engine claims and the process dies before it answers. The claim stored the
/// resume context in its own transaction and the delivery is still pending with its body, so
/// after the restart the run finishes and prints exactly once. Mutation: leave the context
/// out of the claim (the recovered run is interrupted, nothing prints).
#[test]
fn crash_between_claim_and_run() {
    let d = tempfile::tempdir().unwrap();
    let clock = ManualClock::new(Timestamp::from_millis(START_MS));
    let row;
    {
        let w = World::start(d.path(), &clock);
        row = w.receive(77);
        let h = w.hand_off(Flaky::new(&w.engine, 0, 1));
        let r = block_on(h.run_once()).unwrap();
        assert_eq!(r.deferred, 1);
        // The claim is durable with its context; nothing ran.
        assert_eq!(w.run_count(), 1);
        let queued = block_on(w.runs.unfinished()).unwrap();
        assert!(block_on(w.runs.load_context(&queued[0])).unwrap().is_some());
        assert!(w.notify.calls().is_empty());
    }
    let w = World::start(d.path(), &clock);
    assert_eq!(
        w.state(row),
        DeliveryState::Pending,
        "the row is still to be re-fed"
    );
    let rep = w.drive(w.engine.recover()).unwrap();
    assert_eq!(
        rep.interrupted, 0,
        "a queued run with its context is resumed"
    );
    let h = w.hand_off(w.engine.clone());
    assert_eq!(block_on(h.run_once()).unwrap().handed_off, 1);
    w.drive(w.engine.run_until_idle());
    assert_eq!(w.run_count(), 1, "the run exists once");
    assert_eq!(terminal_runs(&w), vec![RunState::Succeeded]);
    assert_eq!(w.notify.calls().len(), 1, "it printed exactly once");
    assert_eq!(w.state(row), DeliveryState::HandedOff);
    assert!(
        block_on(w.deliveries.get(row))
            .unwrap()
            .unwrap()
            .delivery
            .body
            .is_none()
    );
}

/// H-1. A run still `Queued` when the process stops, after the delivery's body was cleared at
/// hand-off, is resumed after the restart and prints once. Mutation: as above.
#[test]
fn queued_run_survives_restart_with_the_body_cleared() {
    let d = tempfile::tempdir().unwrap();
    let clock = ManualClock::new(Timestamp::from_millis(START_MS));
    let row;
    {
        let w = World::start(d.path(), &clock);
        row = w.receive(1042);
        let h = w.hand_off(w.engine.clone());
        assert_eq!(block_on(h.run_once()).unwrap().handed_off, 1);
        // Handed off: the body is gone; the run waits Queued and the process stops.
        assert!(
            block_on(w.deliveries.get(row))
                .unwrap()
                .unwrap()
                .delivery
                .body
                .is_none()
        );
        assert_eq!(terminal_runs(&w), vec![RunState::Queued]);
    }
    for round in 0..2 {
        let w = World::start(d.path(), &clock);
        let rep = w.drive(w.engine.recover()).unwrap();
        w.drive(w.engine.run_until_idle());
        if round == 0 {
            assert_eq!(rep.resumed, 1);
            assert_eq!(terminal_runs(&w), vec![RunState::Succeeded]);
            assert_eq!(w.notify.calls().len(), 1);
        } else {
            // Another restart: nothing is resumed or printed again.
            assert_eq!(rep.resumed, 0);
            assert!(w.notify.calls().is_empty());
        }
        let h = w.hand_off(w.engine.clone());
        assert_eq!(block_on(h.run_once()).unwrap().handed_off, 0);
        assert_eq!(w.run_count(), 1);
    }
}

fn fail_second_flow(d: &Path) {
    raw(d)
        .execute_batch(
            "CREATE TRIGGER failb BEFORE INSERT ON flow_runs \
             WHEN NEW.flow_id = 'order-labels-b' \
             BEGIN SELECT RAISE(ABORT, 'second flow unavailable'); END;",
        )
        .unwrap();
}

const TWO: &[&str] = &["order-labels", "order-labels-b"];

/// M-1. Two flows match one event. The first claims, the second answers `Busy`: the row stays
/// pending with its body, and the re-feed creates the second run while the first answers
/// `Duplicate`. Mutation: let the claim (or the first flow) move the row off `pending`.
#[test]
fn second_flow_busy_keeps_the_delivery_pending_until_it_claims() {
    let d = tempfile::tempdir().unwrap();
    let clock = ManualClock::new(Timestamp::from_millis(START_MS));
    let w = World::start_with(d.path(), &clock, TWO);
    let row = w.receive(5);
    fail_second_flow(d.path());
    let h = w.hand_off(w.engine.clone());
    let r = block_on(h.run_once()).unwrap();
    assert_eq!((r.handed_off, r.deferred), (0, 1));
    assert_eq!(w.state(row), DeliveryState::Pending);
    assert!(
        block_on(w.deliveries.get(row))
            .unwrap()
            .unwrap()
            .delivery
            .body
            .is_some()
    );
    assert_eq!(w.run_count(), 1, "only the first flow claimed");
    raw(d.path()).execute_batch("DROP TRIGGER failb;").unwrap();
    let r = block_on(h.run_once()).unwrap();
    assert_eq!(r.handed_off, 1);
    assert_eq!(w.run_count(), 2);
    assert_eq!(w.state(row), DeliveryState::HandedOff);
    assert!(
        block_on(w.deliveries.get(row))
            .unwrap()
            .unwrap()
            .delivery
            .body
            .is_none()
    );
    w.drive(w.engine.run_until_idle());
    assert_eq!(w.notify.calls().len(), 2, "each flow printed once");
}

/// M-1. The process stops between the two claims: after the restart the re-feed creates the
/// second flow's run and the first flow's run is not duplicated.
#[test]
fn crash_between_two_flow_claims() {
    let d = tempfile::tempdir().unwrap();
    let clock = ManualClock::new(Timestamp::from_millis(START_MS));
    let row;
    {
        let w = World::start_with(d.path(), &clock, TWO);
        row = w.receive(6);
        fail_second_flow(d.path());
        let h = w.hand_off(w.engine.clone());
        block_on(h.run_once()).unwrap();
        assert_eq!(w.run_count(), 1);
        // The process stops here, with the second flow unclaimed.
    }
    raw(d.path()).execute_batch("DROP TRIGGER failb;").unwrap();
    let w = World::start_with(d.path(), &clock, TWO);
    assert_eq!(w.state(row), DeliveryState::Pending);
    w.drive(w.engine.recover()).unwrap();
    let h = w.hand_off(w.engine.clone());
    assert_eq!(block_on(h.run_once()).unwrap().handed_off, 1);
    w.drive(w.engine.run_until_idle());
    assert_eq!(w.run_count(), 2);
    assert_eq!(w.notify.calls().len(), 2, "one print per flow, none twice");
    assert_eq!(
        terminal_runs(&w),
        vec![RunState::Succeeded, RunState::Succeeded]
    );
}

/// Expiry counts from receipt, but a restart re-feeds before it expires anything. Mutation:
/// make `sweep_gated` ignore the gate.
#[test]
fn restart_refeeds_before_expiry() {
    let d = tempfile::tempdir().unwrap();
    let clock = ManualClock::new(Timestamp::from_millis(START_MS));
    let (a, b) = {
        let w = World::start(d.path(), &clock);
        (w.receive(1), w.receive(2))
    };
    // The process was down for 25 hours: both rows are older than the 24 hour retention.
    clock.advance(Duration::from_secs(25 * 3600));
    let w = World::start(d.path(), &clock);
    let gate = RefeedGate::new();
    let retention = Retention::default();
    // The first sweep after the restart runs before any hand-off: it expires nothing.
    block_on(sweep_gated(&*w.deliveries, &clock, &retention, &gate));
    assert_eq!(w.state(a), DeliveryState::Pending);
    assert_eq!(w.state(b), DeliveryState::Pending);
    // The engine refuses the first row: the second is not offered, the gate stays closed, and
    // a sweep still expires nothing.
    let flaky = Flaky::new(&w.engine, 1, 0);
    let h = w.hand_off(flaky).with_gate(gate.clone());
    block_on(h.run_once()).unwrap();
    assert!(!gate.is_open());
    block_on(sweep_gated(&*w.deliveries, &clock, &retention, &gate));
    assert_eq!(block_on(w.deliveries.pending_count()).unwrap(), 2);
    // A clean pass feeds both rows, although they are past the retention, and opens the gate.
    let r = block_on(h.run_once()).unwrap();
    assert_eq!(r.handed_off, 2);
    assert!(gate.is_open());
    assert_eq!(w.state(a), DeliveryState::HandedOff);
    assert_eq!(w.run_count(), 2);
    // From now on a row that stays pending past the retention is expired, body gone.
    let c = w.receive(3);
    let h = w
        .hand_off(Flaky::new(&w.engine, 1, 0))
        .with_gate(gate.clone());
    block_on(h.run_once()).unwrap();
    block_on(sweep_gated(&*w.deliveries, &clock, &retention, &gate));
    assert_eq!(w.state(c), DeliveryState::Dropped(DropReason::Expired));
    let got = block_on(w.deliveries.get(c)).unwrap().unwrap().delivery;
    assert!(got.body.is_none());
    drop(w.db);
}

// ---- when a flow last changed (`flow.list` `updated_at`, version 3) ---------------------

#[test]
fn flow_list_has_updated_at() {
    let d = tempfile::tempdir().unwrap();
    let clock = ManualClock::new(Timestamp::from_millis(START_MS));
    let db = Arc::new(AutomationDb::open_in(d.path()).unwrap());
    let flows = SqliteFlowStore::new(Arc::clone(&db), Arc::new(clock.clone()));
    let fid = FlowId::parse("order-labels").unwrap();
    let at = |flows: &SqliteFlowStore| {
        let l = flows.list_with_updated_at().unwrap();
        assert_eq!(l.len(), 1);
        (l[0].0.enabled, l[0].1)
    };
    block_on(flows.put_revision(
        parse_flow(&flow_file("order-labels")).unwrap(),
        &Actor::System,
    ))
    .unwrap();
    assert_eq!(at(&flows), (false, START_MS / 1000), "a revision stored");
    clock.advance(Duration::from_secs(90));
    block_on(flows.set_enabled(&fid, true, &Actor::System)).unwrap();
    assert_eq!(at(&flows), (true, START_MS / 1000 + 90), "the flag changed");
    clock.advance(Duration::from_secs(30));
    let mut next = parse_flow(&flow_file("order-labels")).unwrap();
    next.revision = 2;
    block_on(flows.put_revision(next, &Actor::System)).unwrap();
    assert_eq!(at(&flows), (false, START_MS / 1000 + 120), "a new revision");
    // The listing and the trait's `list` agree on the flows.
    assert_eq!(block_on(FlowStore::list(&flows)).unwrap().len(), 1);
}

#[test]
fn migration_v3_from_v2_file() {
    let d = tempfile::tempdir().unwrap();
    let clock = ManualClock::new(Timestamp::from_millis(START_MS));
    let p = d.path().join(FILE_NAME);
    // A file written by the previous build (version 2) with a flow in it.
    drop(AutomationDb::open_with(&p, &MIGRATIONS[..2]).unwrap());
    let def = parse_flow(&flow_file("order-labels")).unwrap();
    let canon = reyin_flow::canonical_bytes(&def);
    raw(d.path())
        .execute(
            "INSERT INTO flow_revisions (flow_id, revision, is_current, enabled, definition, \
             definition_hash) VALUES ('order-labels', 1, 1, 1, ?1, ?2)",
            rusqlite::params![
                String::from_utf8(canon).unwrap(),
                &reyin_flow::definition_hash(&def)[..]
            ],
        )
        .unwrap();
    assert_eq!(
        raw(d.path())
            .pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
            .unwrap(),
        2
    );
    // The new build upgrades it in place: the flow stays with an unknown time (0). Version 4
    // disables it (nothing records that a person approved it).
    let db = Arc::new(AutomationDb::open_in(d.path()).unwrap());
    assert_eq!(db.user_version().unwrap(), 4);
    let flows = SqliteFlowStore::new(Arc::clone(&db), Arc::new(clock.clone()));
    let l = flows.list_with_updated_at().unwrap();
    assert_eq!((l.len(), l[0].0.enabled, l[0].1), (1, false, 0));
    // The next change stamps it.
    let fid = FlowId::parse("order-labels").unwrap();
    block_on(flows.set_enabled(&fid, true, &Actor::System)).unwrap();
    assert_eq!(flows.list_with_updated_at().unwrap()[0].1, START_MS / 1000);
}

// ---- the approval marker (version 4) --------------------------------------------------

const HASH_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const HASH_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn marker_of(d: &Path, id: &str, rev: u32) -> Option<String> {
    raw(d)
        .query_row(
            "SELECT approved_hash FROM flow_revisions WHERE flow_id = ?1 AND revision = ?2",
            rusqlite::params![id, rev],
            |r| r.get(0),
        )
        .unwrap()
}

fn rev_of(id: &str, n: u32) -> reyin_flow::FlowDef {
    let mut def = parse_flow(&flow_file(id)).unwrap();
    def.revision = n;
    def
}

#[test]
fn v4_disables_legacy_enabled_rows() {
    let d = tempfile::tempdir().unwrap();
    let clock = ManualClock::new(Timestamp::from_millis(START_MS));
    let p = d.path().join(FILE_NAME);
    // A file written by the previous build (version 3): an enabled flow, another one disabled
    // with a previous revision, and an audit row.
    drop(AutomationDb::open_with(&p, &MIGRATIONS[..3]).unwrap());
    let ins = |id: &str, rev: u32, cur: bool, enabled: bool| {
        let def = rev_of(id, rev);
        raw(d.path())
            .execute(
                "INSERT INTO flow_revisions (flow_id, revision, is_current, enabled, definition, \
                 definition_hash, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 77)",
                rusqlite::params![
                    id,
                    rev,
                    cur,
                    enabled,
                    String::from_utf8(reyin_flow::canonical_bytes(&def)).unwrap(),
                    &reyin_flow::definition_hash(&def)[..]
                ],
            )
            .unwrap();
    };
    ins("order-labels", 1, false, false);
    ins("order-labels", 2, true, true);
    ins("other-flow", 1, true, false);
    let defs_before: Vec<String> = raw(d.path())
        .prepare("SELECT definition FROM flow_revisions ORDER BY flow_id, revision")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    let audit_before = all_bytes_of_audit(d.path());

    let db = Arc::new(AutomationDb::open_in(d.path()).unwrap());
    assert_eq!(db.user_version().unwrap(), 4);
    let flows = SqliteFlowStore::new(Arc::clone(&db), Arc::new(clock.clone()));
    let l = flows.list_with_updated_at().unwrap();
    assert_eq!(l.len(), 2);
    for (f, at, approved) in &l {
        assert!(!f.enabled, "{} must be disabled", f.def.id);
        assert!(!approved, "{} has no marker", f.def.id);
        assert_eq!(*at, 77, "the time is untouched");
    }
    assert_eq!(flows.unapproved_count().unwrap(), 2);
    let defs_after: Vec<String> = raw(d.path())
        .prepare("SELECT definition FROM flow_revisions ORDER BY flow_id, revision")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    assert_eq!(defs_before, defs_after, "definitions are untouched");
    assert_eq!(
        audit_before,
        all_bytes_of_audit(d.path()),
        "audit is untouched"
    );
    assert_eq!(marker_of(d.path(), "order-labels", 2), None);
}

fn all_bytes_of_audit(d: &Path) -> Vec<(i64, String)> {
    raw(d)
        .prepare("SELECT seq, method FROM audit_log ORDER BY seq")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(|r| r.unwrap())
        .collect()
}

#[test]
fn put_approved_revision_stores_row_and_marker_together() {
    let d = tempfile::tempdir().unwrap();
    let clock = ManualClock::new(Timestamp::from_millis(START_MS));
    let db = Arc::new(AutomationDb::open_in(d.path()).unwrap());
    let flows = SqliteFlowStore::new(Arc::clone(&db), Arc::new(clock.clone()));
    let fid = FlowId::parse("order-labels").unwrap();
    assert_eq!(flows.is_approved(&fid).unwrap(), None);
    let s = flows
        .put_approved_revision(&rev_of("order-labels", 1), HASH_A, &Actor::System)
        .unwrap();
    assert!(!s.enabled, "an approved revision is stored disabled");
    assert_eq!(flows.is_approved(&fid).unwrap(), Some(true));
    assert_eq!(
        marker_of(d.path(), "order-labels", 1).as_deref(),
        Some(HASH_A)
    );
    // A revision that is not newer is refused and leaves the row and its marker as they were.
    assert!(matches!(
        flows.put_approved_revision(&rev_of("order-labels", 1), HASH_B, &Actor::System),
        Err(reyin_flow::StoreError::Conflict)
    ));
    assert_eq!(
        marker_of(d.path(), "order-labels", 1).as_deref(),
        Some(HASH_A)
    );
    // The next approval carries its own hash; the old row keeps its own.
    flows
        .put_approved_revision(&rev_of("order-labels", 2), HASH_B, &Actor::System)
        .unwrap();
    assert_eq!(
        marker_of(d.path(), "order-labels", 2).as_deref(),
        Some(HASH_B)
    );
    assert_eq!(
        marker_of(d.path(), "order-labels", 1).as_deref(),
        Some(HASH_A)
    );
    assert_eq!(flows.unapproved_count().unwrap(), 0);
}

#[test]
fn approval_hash_must_be_64_lowercase_hex_and_nothing_is_stored_otherwise() {
    let d = tempfile::tempdir().unwrap();
    let clock = ManualClock::new(Timestamp::from_millis(START_MS));
    let db = Arc::new(AutomationDb::open_in(d.path()).unwrap());
    let flows = SqliteFlowStore::new(Arc::clone(&db), Arc::new(clock.clone()));
    let upper = "A".repeat(64);
    for bad in ["", "abc", &upper, &"g".repeat(64), &"a".repeat(65)] {
        assert!(
            matches!(
                flows.put_approved_revision(&rev_of("order-labels", 1), bad, &Actor::System),
                Err(reyin_flow::StoreError::Invalid { .. })
            ),
            "{bad:?}"
        );
    }
    assert!(block_on(FlowStore::list(&flows)).unwrap().is_empty());
}

#[test]
fn put_revision_never_approves_and_a_continuation_inherits_the_marker() {
    let d = tempfile::tempdir().unwrap();
    let clock = ManualClock::new(Timestamp::from_millis(START_MS));
    let db = Arc::new(AutomationDb::open_in(d.path()).unwrap());
    let flows = SqliteFlowStore::new(Arc::clone(&db), Arc::new(clock.clone()));
    let a = FlowId::parse("order-labels").unwrap();
    let b = FlowId::parse("other-flow").unwrap();
    // A first revision through the trait has no marker.
    block_on(flows.put_revision(rev_of("other-flow", 1), &Actor::System)).unwrap();
    assert_eq!(flows.is_approved(&b).unwrap(), Some(false));
    // A later one copies what the replaced revision had: none here.
    block_on(flows.put_revision(rev_of("other-flow", 2), &Actor::System)).unwrap();
    assert_eq!(flows.is_approved(&b).unwrap(), Some(false));
    // An approved flow: the continuation is approved with the same hash, the flag is not.
    flows
        .put_approved_revision(&rev_of("order-labels", 1), HASH_A, &Actor::System)
        .unwrap();
    block_on(flows.set_enabled(&a, true, &Actor::System)).unwrap();
    block_on(flows.put_revision(rev_of("order-labels", 2), &Actor::System)).unwrap();
    assert_eq!(flows.is_approved(&a).unwrap(), Some(true));
    assert_eq!(
        marker_of(d.path(), "order-labels", 2).as_deref(),
        Some(HASH_A)
    );
    let l = flows.list_with_updated_at().unwrap();
    assert!(l.iter().all(|(f, _, ok)| *ok == (f.def.id == a)));
    // The marker goes with the flow: a new flow of the same id starts unapproved.
    block_on(flows.delete(&a, &Actor::System)).unwrap();
    assert_eq!(flows.is_approved(&a).unwrap(), None);
    block_on(flows.put_revision(rev_of("order-labels", 1), &Actor::System)).unwrap();
    assert_eq!(flows.is_approved(&a).unwrap(), Some(false));
}

#[test]
fn a_revision_with_other_content_does_not_inherit_the_marker() {
    let d = tempfile::tempdir().unwrap();
    let clock = ManualClock::new(Timestamp::from_millis(START_MS));
    let db = Arc::new(AutomationDb::open_in(d.path()).unwrap());
    let flows = SqliteFlowStore::new(Arc::clone(&db), Arc::new(clock.clone()));
    let a = FlowId::parse("order-labels").unwrap();
    flows
        .put_approved_revision(&rev_of("order-labels", 1), HASH_A, &Actor::System)
        .unwrap();
    // Another document (the flow name differs): stored, but with no marker.
    let mut other = rev_of("order-labels", 2);
    other.name = "Another name".into();
    block_on(flows.put_revision(other, &Actor::System)).unwrap();
    assert_eq!(flows.is_approved(&a).unwrap(), Some(false));
    assert_eq!(marker_of(d.path(), "order-labels", 2), None);
    assert_eq!(flows.approval(&a).unwrap(), Some((false, None)));
    // Only the revision number differs: the marker follows.
    flows
        .put_approved_revision(&rev_of("order-labels", 3), HASH_B, &Actor::System)
        .unwrap();
    block_on(flows.put_revision(rev_of("order-labels", 4), &Actor::System)).unwrap();
    assert_eq!(
        flows.approval(&a).unwrap(),
        Some((true, Some(HASH_B.to_owned())))
    );
}

#[test]
fn a_marker_never_stands_for_other_content() {
    let d = tempfile::tempdir().unwrap();
    let clock = ManualClock::new(Timestamp::from_millis(START_MS));
    let db = Arc::new(AutomationDb::open_in(d.path()).unwrap());
    let flows = SqliteFlowStore::new(Arc::clone(&db), Arc::new(clock.clone()));
    let a = FlowId::parse("order-labels").unwrap();
    flows
        .put_approved_revision(&rev_of("order-labels", 1), HASH_A, &Actor::System)
        .unwrap();
    assert_eq!(flows.is_approved(&a).unwrap(), Some(true));
    assert_eq!(flows.unapproved_count().unwrap(), 0);
    // A marker computed for another document (as a row edited by hand would carry) is no marker.
    raw(d.path())
        .execute(
            "UPDATE flow_revisions SET approved_content_hash = zeroblob(32) WHERE flow_id = 'order-labels'",
            [],
        )
        .unwrap();
    assert_eq!(flows.is_approved(&a).unwrap(), Some(false));
    assert_eq!(flows.unapproved_count().unwrap(), 1);
    let l = flows.list_with_updated_at().unwrap();
    assert!(!l[0].2);
}
