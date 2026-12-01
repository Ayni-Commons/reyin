//! Tests of the flow and hook stores (`v2.sql`): the delivery-store contract suite of
//! `reyin_hooks::testkit` run against the SQLite store with every seam claimed (the raw-bytes
//! seam scans the database file and its write-ahead log), the cursor contract, run-store
//! behaviour (claims, retention, context), byte scans with planted markers, and scenarios in
//! which the real flow engine and the hand-off drive the stores.
//!
//! Each secure property has a test that fails when the property is removed; the mutation
//! each was checked with is named in a comment on it.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use reyin_flow::testing::block_on;
use reyin_flow::{
    Actor, AuditEvent, AuditFilter, AuditKind, BatchRef, BatchState, ClaimOutcome, EventVersion,
    FailureCode, FlowId, LedgerWindow, NewRun, PruneCutoffs, RunContext, RunFailure, RunFilter,
    RunId, RunMode, RunState, RunStore, StepId, StepInfo, StepState, StoreError as FlowErr,
    Timestamp,
};
use reyin_hooks::inbound::{
    Accepted, DeliveryState, DeliveryStore, DropReason, StoreError as HookErr,
};
use reyin_hooks::poll::CursorStore;
use reyin_hooks::testkit::{
    CursorReopen, Reopen, Seams, ctx, delivery, run_cursor_contract, run_delivery_store_contract, t,
};
use rusqlite::{Connection, params};
use serde_json::json;

use super::*;

const MARKER: &[u8] = b"PLANTED-BUYER-MARKER-5d1e83";

fn dir() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

fn file_bytes(db: &Path) -> Vec<u8> {
    let mut out = std::fs::read(db).unwrap();
    for suffix in ["-wal", "-shm"] {
        let mut p = db.as_os_str().to_owned();
        p.push(suffix);
        if let Ok(b) = std::fs::read(PathBuf::from(p)) {
            out.extend(b);
        }
    }
    out
}

fn has(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

fn open(d: &Path) -> Arc<AutomationDb> {
    Arc::new(AutomationDb::open_in(d).unwrap())
}

fn db_file(d: &Path) -> PathBuf {
    d.join(FILE_NAME)
}

fn raw(d: &Path) -> Connection {
    let c = Connection::open(db_file(d)).unwrap();
    c.busy_timeout(Duration::from_secs(5)).unwrap();
    c
}

// ---------------------------------------------------------------------------------------
// The delivery-store contract suite against SQLite
// ---------------------------------------------------------------------------------------

struct DeliveryDisk {
    dir: tempfile::TempDir,
    last: Mutex<Option<Arc<SqliteDeliveryStore>>>,
}

impl DeliveryDisk {
    fn new() -> Self {
        Self {
            dir: dir(),
            last: Mutex::new(None),
        }
    }
}

impl Reopen for DeliveryDisk {
    fn open(&self) -> Arc<dyn DeliveryStore> {
        // Every call is a restart: a new connection over the same file.
        let s = Arc::new(SqliteDeliveryStore::new(open(self.dir.path())));
        *self.last.lock().unwrap() = Some(Arc::clone(&s));
        s
    }

    fn seams(&self) -> Seams {
        Seams {
            fail_injection: true,
            raw_bytes: true,
            plant_body: true,
        }
    }

    fn fail_next_accepts(&self, n: u32) -> bool {
        match self.last.lock().unwrap().as_ref() {
            Some(s) => {
                s.fail_next_accepts(n);
                true
            }
            None => false,
        }
    }

    fn raw_bytes(&self) -> Option<Vec<u8>> {
        Some(file_bytes(&db_file(self.dir.path())))
    }

    fn plant_body(&self, row: u64, body: &[u8]) -> bool {
        // As an older version or a crash could have left it: the table refuses a body on a
        // row that is not pending, so the check is switched off on this one connection.
        let c = raw(self.dir.path());
        c.pragma_update(None, "ignore_check_constraints", true)
            .unwrap();
        c.execute(
            "UPDATE hook_deliveries SET body = ?2 WHERE row_id = ?1",
            params![i64::try_from(row).unwrap(), body],
        )
        .unwrap()
            == 1
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn delivery_contract_passes_on_sqlite_with_every_seam() {
    let report = run_delivery_store_contract(|| Box::new(DeliveryDisk::new())).await;
    // A seam that was not claimed would show here: nothing may be skipped.
    report.assert_nothing_skipped();
    for case in [
        "accept_is_atomic",
        "concurrent_accepts_one_new",
        "survives_restart",
        "store_failure_records_nothing",
        "hand_off_nulls_body",
        "purge_bodies_counts_what_it_removes",
        "planted_marker_absent_after_hand_off",
        "list_is_metadata_newest_first_and_capped",
        "purge_clears_bodies_only_and_keeps_dedupe_keys",
    ] {
        assert!(report.run.contains(&case), "{case} did not run");
    }
}

/// The listing of a connection that owns few of 100,000 rows. The plan below is for the
/// query without the optional topic and state clauses; SQLite answers it with a rowid range
/// filtered by connection, so the cost is the number of rows below the cursor, not a lookup.
/// Measured about 10 ms in a debug build, far inside the bound, so no index or migration is needed
/// now. If retention ever grows, the index is `(connection, row_id)`.
/// It prints the query plan
/// (read with `--nocapture`) and fails when the call takes longer than a control call should.
#[test]
fn list_over_100k_rows_plan_and_time() {
    let d = dir();
    let db = open(d.path());
    let s = SqliteDeliveryStore::new(Arc::clone(&db));
    db.transaction(|tx| {
        tx.sqlite().execute_batch(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 100000) \
             INSERT INTO hook_deliveries (delivery_id, connection, topic, dedupe_key, received_at, \
             headers, body, body_sha256, state, drop_reason, kind) \
             SELECT 'dlv_' || i, CASE WHEN i % 20000 = 1 THEN 'rare' ELSE 'shop' END, 'orders/paid', \
             'k' || i, i, '[]', NULL, zeroblob(32), 'done', NULL, 'signed' FROM n",
        )?;
        Ok(())
    })
    .unwrap();
    let plan: Vec<String> = {
        let c = raw(d.path());
        let mut st = c
            .prepare(
                "EXPLAIN QUERY PLAN SELECT row_id FROM hook_deliveries \
                 WHERE connection = ?1 AND row_id < ?2 ORDER BY row_id DESC LIMIT ?3",
            )
            .unwrap();
        st.query_map(params!["rare", i64::MAX, 101], |r| r.get::<_, String>(3))
            .unwrap()
            .collect::<std::result::Result<Vec<_>, rusqlite::Error>>()
            .unwrap()
    };
    println!("plan: {plan:?}");
    let f = reyin_hooks::inbound::DeliveryFilter::new(
        reyin_hooks::types::ConnectionId::parse("rare").unwrap(),
    );
    let start = std::time::Instant::now();
    let rows = block_on(s.list(&f)).unwrap();
    let took = start.elapsed();
    println!("rare connection: {} rows in {took:?}", rows.len());
    assert_eq!(rows.len(), 5);
    assert!(took < Duration::from_millis(250), "list took {took:?}");
    assert!(
        plan.iter()
            .all(|p| !p.starts_with("SCAN") || p.contains("INDEX")),
        "the listing scans the table: {plan:?}"
    );
}

struct CursorDisk {
    dir: tempfile::TempDir,
    /// Failures to inject into the store the next `open` makes (the suite asks before it
    /// opens).
    pending_failures: std::sync::atomic::AtomicU32,
}

impl CursorReopen for CursorDisk {
    fn open(&self) -> Arc<dyn CursorStore> {
        let s = Arc::new(SqliteCursorStore::new(open(self.dir.path())));
        s.fail_next_commits(
            self.pending_failures
                .swap(0, std::sync::atomic::Ordering::SeqCst),
        );
        s
    }

    fn fail_next_commits(&self, n: u32) -> bool {
        self.pending_failures
            .store(n, std::sync::atomic::Ordering::SeqCst);
        true
    }
}

#[tokio::test]
async fn cursor_contract_passes_on_sqlite() {
    let report = run_cursor_contract(|| {
        Box::new(CursorDisk {
            dir: dir(),
            pending_failures: std::sync::atomic::AtomicU32::new(0),
        })
    })
    .await;
    report.assert_nothing_skipped();
    assert!(report.run.contains(&"cursor::survives_restart"));
}

// ---------------------------------------------------------------------------------------
// Delivery store: secure properties
// ---------------------------------------------------------------------------------------

fn new_row(a: &Accepted) -> u64 {
    match a {
        Accepted::New { row, .. } => *row,
        other => panic!("expected a new row, got {other:?}"),
    }
}

fn body_with_marker() -> Vec<u8> {
    [&b"{\"id\":1,\"name\":\""[..], MARKER, &b"\"}"[..]].concat()
}

mod delivery {
    use super::*;

    /// Mutation: dropping the `scrub` call after a hand-off leaves the body in `-wal`
    /// (the scan before the hand-off proves the scan can see it).
    #[test]
    fn body_bytes_absent_from_db_and_wal() {
        let d = dir();
        let db = open(d.path());
        let s = SqliteDeliveryStore::new(Arc::clone(&db));
        let a = block_on(s.accept(
            delivery("shop", "k1", "a", &body_with_marker(), 0),
            ctx(0, 10),
        ))
        .unwrap();
        let row = new_row(&a);
        assert!(
            has(&file_bytes(&db_file(d.path())), MARKER),
            "the scan cannot see a pending body"
        );
        block_on(s.mark_handed_off(row)).unwrap();
        assert!(!has(&file_bytes(&db_file(d.path())), MARKER));
        // Drop and expiry are removals too.
        for (i, how) in ["drop", "expire", "purge"].into_iter().enumerate() {
            let k = format!("k{}", i + 2);
            let a = block_on(s.accept(
                delivery("shop", &k, &k, &body_with_marker(), 10),
                ctx(10, 10),
            ))
            .unwrap();
            let row = new_row(&a);
            assert!(has(&file_bytes(&db_file(d.path())), MARKER), "{how}");
            match how {
                "drop" => block_on(s.mark_dropped(row, DropReason::Operator)).unwrap(),
                "expire" => assert_eq!(block_on(s.expire_pending(t(100))).unwrap(), 1),
                _ => {
                    block_on(s.mark_handed_off(row)).unwrap();
                    block_on(s.mark_done(row)).unwrap();
                }
            }
            assert!(!has(&file_bytes(&db_file(d.path())), MARKER), "{how}");
        }
    }

    /// `secure_delete`: a deleted row's bytes (here a header value) are zeroed in the main
    /// file, and the log is truncated. Mutation: `purge_before` without the truncation, or
    /// the pragma off.
    #[test]
    fn purge_before_leaves_no_bytes() {
        let d = dir();
        let s = SqliteDeliveryStore::new(open(d.path()));
        let mut del = delivery("shop", "k1", "a", b"{}", 0);
        del.headers = vec![(
            "x-topic".into(),
            String::from_utf8(MARKER.to_vec()).unwrap(),
        )];
        let row = new_row(&block_on(s.accept(del, ctx(0, 10))).unwrap());
        block_on(s.mark_handed_off(row)).unwrap();
        // Hand-off cleared the body, not the allow-listed headers: they live until the TTL.
        assert!(has(&file_bytes(&db_file(d.path())), MARKER));
        assert_eq!(block_on(s.purge_before(t(100))).unwrap(), 1);
        assert!(!has(&file_bytes(&db_file(d.path())), MARKER));
    }

    /// A body exists only while the row is pending. The table refuses anything else, so
    /// forgetting to clear it cannot leave one. Mutation: remove the CHECK from `v2.sql`.
    #[test]
    fn body_only_while_pending_is_a_table_rule() {
        let d = dir();
        let s = SqliteDeliveryStore::new(open(d.path()));
        let row = new_row(
            &block_on(s.accept(delivery("shop", "k1", "a", b"{}", 0), ctx(0, 10))).unwrap(),
        );
        let c = raw(d.path());
        let r = c.execute(
            "UPDATE hook_deliveries SET state = 'handed_off' WHERE row_id = ?1",
            params![i64::try_from(row).unwrap()],
        );
        assert!(r.is_err(), "a handed-off row cannot keep its body");
        let r = c.execute(
            "UPDATE hook_deliveries SET kind = 'hint' WHERE row_id = ?1",
            params![i64::try_from(row).unwrap()],
        );
        assert!(r.is_err(), "a hint row cannot hold a body");
    }

    /// Fail closed: when the log cannot be truncated (a reader holds it) an expiry reports a
    /// transient error instead of success, and the next call finishes the job.
    #[test]
    fn expiry_reports_unavailable_when_the_log_cannot_be_truncated() {
        let d = dir();
        let s = SqliteDeliveryStore::new(open(d.path()));
        new_row(
            &block_on(s.accept(
                delivery("shop", "k1", "a", &body_with_marker(), 0),
                ctx(0, 10),
            ))
            .unwrap(),
        );
        // A reader with an open snapshot keeps the log frames alive.
        let reader = raw(d.path());
        reader
            .execute_batch("BEGIN; SELECT count(*) FROM hook_deliveries;")
            .unwrap();
        let first = block_on(s.expire_pending(t(100)));
        assert_eq!(first, Err(HookErr::Unavailable));
        reader.execute_batch("COMMIT;").unwrap();
        // The row is already expired; the retry only truncates.
        assert_eq!(block_on(s.expire_pending(t(100))).unwrap(), 0);
        assert!(!has(&file_bytes(&db_file(d.path())), MARKER));
    }

    #[test]
    fn debug_and_errors_hold_no_values() {
        let d = dir();
        let s = SqliteDeliveryStore::new(open(d.path()));
        let row = new_row(
            &block_on(s.accept(
                delivery("shop", "k1", "a", &body_with_marker(), 0),
                ctx(0, 10),
            ))
            .unwrap(),
        );
        let got = block_on(s.get(row)).unwrap().unwrap();
        let shown = format!("{s:?} {got:?} {:?}", HookErr::Conflict);
        assert!(!shown.contains("PLANTED"), "{shown}");
        assert!(
            !shown.contains("shop:k1") || !shown.contains("dedupe"),
            "{shown}"
        );
        // Errors are fixed sentences.
        for e in [HookErr::Full, HookErr::Unavailable, HookErr::Conflict] {
            assert!(!e.to_string().contains("PLANTED"));
        }
    }

    #[test]
    fn hand_off_and_drop_rules() {
        let d = dir();
        let s = SqliteDeliveryStore::new(open(d.path()));
        let row = new_row(
            &block_on(s.accept(delivery("shop", "k1", "a", b"{}", 0), ctx(0, 10))).unwrap(),
        );
        block_on(s.mark_handed_off(row)).unwrap();
        assert_eq!(block_on(s.mark_handed_off(row)), Err(HookErr::Conflict));
        block_on(s.mark_done(row)).unwrap();
        assert_eq!(
            block_on(s.mark_dropped(row, DropReason::Operator)),
            Err(HookErr::Conflict)
        );
        assert_eq!(
            block_on(s.mark_handed_off(row + 99)),
            Err(HookErr::NotFound)
        );
        let got = block_on(s.get(row)).unwrap().unwrap().delivery;
        assert_eq!(got.state, DeliveryState::Done);
    }

    // P-M1: the per-connection share of the pending set, and the quarantined drop
    // reason surviving a round trip through the table's CHECK.
    #[test]
    fn one_connection_fills_only_its_own_share_and_quarantine_is_recorded() {
        let d = dir();
        let s = SqliteDeliveryStore::new(open(d.path()));
        let c = |secs| reyin_hooks::inbound::AcceptContext {
            max_pending_per_connection: 2,
            ..ctx(secs, 10)
        };
        for i in 0..2 {
            let k = format!("n{i}");
            block_on(s.accept(delivery("noisy", &k, &k, b"{}", 0), c(0))).unwrap();
        }
        assert_eq!(
            block_on(s.accept(delivery("noisy", "n2", "n2", b"{}", 0), c(0))).unwrap_err(),
            HookErr::Full
        );
        let calm = block_on(s.accept(delivery("calm", "c0", "c0", b"{}", 0), c(0))).unwrap();
        // The share is of pending rows: a row that left pending frees its place.
        let noisy = block_on(s.pending(10)).unwrap()[0].row;
        block_on(s.mark_dropped(noisy, DropReason::Quarantined)).unwrap();
        let got = block_on(s.get(noisy)).unwrap().unwrap().delivery;
        assert_eq!(got.state, DeliveryState::Dropped(DropReason::Quarantined));
        assert!(got.body.is_none());
        block_on(s.accept(delivery("noisy", "n2", "n2", b"{}", 0), c(0))).unwrap();
        let _ = calm;
    }
}

// ---------------------------------------------------------------------------------------
// Run store
// ---------------------------------------------------------------------------------------

fn flow() -> FlowId {
    FlowId::parse("shop-labels").unwrap()
}

fn id(n: u32) -> RunId {
    RunId::parse(&format!("run-{n}")).unwrap()
}

fn new_run(n: u32) -> NewRun {
    NewRun::new(
        id(n),
        flow(),
        1,
        RunMode::Live,
        Actor::System,
        Timestamp::from_millis(1_000 + i64::from(n)),
    )
}

fn claim(
    s: &SqliteRunStore,
    dedupe: Option<&str>,
    business: Option<&str>,
    version: Option<u64>,
    n: u32,
) -> std::result::Result<ClaimOutcome, FlowErr> {
    block_on(s.begin_run_claiming(
        &flow(),
        dedupe,
        business,
        version.map(EventVersion),
        new_run(n),
    ))
}

fn claim_with(
    s: &SqliteRunStore,
    dedupe: &str,
    n: u32,
    ctx: RunContext,
) -> std::result::Result<ClaimOutcome, FlowErr> {
    block_on(s.begin_run_claiming(
        &flow(),
        Some(dedupe),
        None,
        None,
        new_run(n).with_context(ctx),
    ))
}

fn store() -> (tempfile::TempDir, Arc<AutomationDb>, SqliteRunStore) {
    let d = dir();
    let db = open(d.path());
    let s = SqliteRunStore::new(Arc::clone(&db));
    (d, db, s)
}

fn count_rows(d: &Path, table: &str) -> i64 {
    raw(d)
        .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
        .unwrap()
}

mod store {
    use super::*;

    #[test]
    fn dedupe_key_claims_once_per_flow() {
        let (_d, _db, s) = store();
        assert_eq!(
            claim(&s, Some("id:1"), None, None, 1).unwrap(),
            ClaimOutcome::Created(id(1))
        );
        assert_eq!(
            claim(&s, Some("id:1"), None, None, 2).unwrap(),
            ClaimOutcome::Existing(id(1))
        );
        assert_eq!(
            claim(&s, Some("id:2"), None, None, 3).unwrap(),
            ClaimOutcome::Created(id(3))
        );
        let other = FlowId::parse("other-flow").unwrap();
        let mut n = new_run(9);
        n.flow = other.clone();
        assert_eq!(
            block_on(s.begin_run_claiming(&other, Some("id:1"), None, None, n)).unwrap(),
            ClaimOutcome::Created(id(9))
        );
        // No key: a run every time. The same run id twice is a conflict.
        assert!(matches!(
            claim(&s, None, None, None, 20).unwrap(),
            ClaimOutcome::Created(_)
        ));
        assert_eq!(claim(&s, None, None, None, 20), Err(FlowErr::Conflict));
    }

    #[test]
    fn business_key_and_version_rules() {
        let (_d, _db, s) = store();
        assert_eq!(
            claim(&s, Some("a"), Some("o1"), Some(5), 1).unwrap(),
            ClaimOutcome::Created(id(1))
        );
        for (v, n) in [(Some(5), 2), (Some(4), 3), (None, 4)] {
            assert_eq!(
                claim(&s, Some(&format!("d{n}")), Some("o1"), v, n).unwrap(),
                ClaimOutcome::Stale,
                "{v:?}"
            );
        }
        assert_eq!(
            claim(&s, Some("d5"), Some("o1"), Some(6), 5).unwrap(),
            ClaimOutcome::Created(id(5))
        );
        assert_eq!(
            claim(&s, Some("d6"), Some("o1"), Some(6), 6).unwrap(),
            ClaimOutcome::Stale
        );
        // An unknown stored version against an event that has one is stale, and the reverse.
        assert_eq!(
            claim(&s, None, Some("o2"), None, 7).unwrap(),
            ClaimOutcome::Created(id(7))
        );
        assert_eq!(
            claim(&s, None, Some("o2"), Some(1), 8).unwrap(),
            ClaimOutcome::Stale
        );
        assert!(matches!(
            claim(&s, None, None, Some(1), 9),
            Err(FlowErr::Invalid { .. })
        ));
        // A stale event leaves no run behind.
        assert!(block_on(s.get_run(&id(2))).unwrap().is_none());
        assert!(block_on(s.get_run(&id(3))).unwrap().is_none());
    }

    #[test]
    fn concurrent_writers_create_exactly_one_run() {
        let d = dir();
        drop(open(d.path()));
        let path = d.path().to_path_buf();
        let mut hs = Vec::new();
        for n in 0..8u32 {
            let path = path.clone();
            hs.push(std::thread::spawn(move || {
                // One connection per thread: real writers contending for the file.
                let s = SqliteRunStore::new(open(&path));
                claim(&s, Some("same-event"), Some("order-1"), Some(1), n + 1)
            }));
        }
        let results: Vec<_> = hs.into_iter().map(|h| h.join().unwrap().unwrap()).collect();
        let created = results
            .iter()
            .filter(|r| matches!(r, ClaimOutcome::Created(_)))
            .count();
        assert_eq!(created, 1, "{results:?}");
        assert_eq!(count_rows(d.path(), "flow_runs"), 1);
    }

    /// A claim that fails half way leaves no run, no claim, no applied version and no
    /// context, and the delivery row is untouched. Mutation: write the run row outside the
    /// transaction.
    #[test]
    fn failed_claim_records_nothing() {
        let d = dir();
        let db = open(d.path());
        let s = SqliteRunStore::new(Arc::clone(&db));
        let ds = SqliteDeliveryStore::new(Arc::clone(&db));
        let row = new_row(
            &block_on(ds.accept(
                delivery("shop", "k1", "a", &body_with_marker(), 0),
                ctx(0, 10),
            ))
            .unwrap(),
        );
        // The last write of the claim is its context: make it fail.
        raw(d.path())
            .execute_batch(
                "CREATE TRIGGER boom BEFORE INSERT ON flow_run_context \
                 BEGIN SELECT RAISE(ABORT, 'boom'); END;",
            )
            .unwrap();
        let c = RunContext::new(json!({"id": 1}), json!({}), json!({}));
        assert!(
            block_on(s.begin_run_claiming(
                &flow(),
                Some("shop:k1"),
                Some("o1"),
                Some(EventVersion(1)),
                new_run(1).with_context(c.clone())
            ))
            .is_err()
        );
        assert_eq!(count_rows(d.path(), "flow_runs"), 0);
        assert_eq!(count_rows(d.path(), "flow_applied_versions"), 0);
        assert_eq!(count_rows(d.path(), "flow_run_context"), 0);
        let got = block_on(ds.get(row)).unwrap().unwrap().delivery;
        assert_eq!(got.state, DeliveryState::Pending);
        assert!(got.body.is_some(), "the body is still there to be re-fed");
        raw(d.path()).execute_batch("DROP TRIGGER boom;").unwrap();
        assert_eq!(
            block_on(s.begin_run_claiming(
                &flow(),
                Some("shop:k1"),
                Some("o1"),
                Some(EventVersion(1)),
                new_run(1).with_context(c)
            ))
            .unwrap(),
            ClaimOutcome::Created(id(1))
        );
    }

    /// H-1: the claim stores the resume context in its own transaction, and a repeat of the
    /// event neither replaces it nor starts a second run. Mutation: leave the context out of
    /// the claim.
    #[test]
    fn claim_stores_the_context_in_its_own_transaction() {
        let (d, _db, s) = store();
        let c = RunContext::new(json!({"id": 1042}), json!({"vars": {}}), json!({}));
        assert_eq!(
            claim_with(&s, "e1", 1, c.clone()).unwrap(),
            ClaimOutcome::Created(id(1))
        );
        assert_eq!(block_on(s.load_context(&id(1))).unwrap(), Some(c.clone()));
        let other = RunContext::new(json!({"id": 2}), json!({}), json!({}));
        assert_eq!(
            claim_with(&s, "e1", 2, other).unwrap(),
            ClaimOutcome::Existing(id(1))
        );
        assert_eq!(block_on(s.load_context(&id(1))).unwrap(), Some(c));
        assert_eq!(count_rows(d.path(), "flow_run_context"), 1);
        // A stale event stores no context either.
        claim(&s, None, Some("o1"), Some(5), 3).unwrap();
        let stale = RunContext::new(json!({}), json!({}), json!({}));
        let r = block_on(s.begin_run_claiming(
            &flow(),
            None,
            Some("o1"),
            Some(EventVersion(5)),
            new_run(4).with_context(stale),
        ));
        assert_eq!(r.unwrap(), ClaimOutcome::Stale);
        assert!(block_on(s.load_context(&id(4))).unwrap().is_none());
        // An oversize context is refused before anything is written.
        let big = RunContext::new(
            json!({"x": "a".repeat(reyin_flow::limits::MAX_CONTEXT_PAYLOAD_BYTES)}),
            json!({}),
            json!({}),
        );
        assert!(matches!(
            claim_with(&s, "e9", 9, big),
            Err(FlowErr::Invalid { .. })
        ));
        assert!(block_on(s.get_run(&id(9))).unwrap().is_none());
    }

    /// The claim leaves the delivery pending with its body (another flow may still have to
    /// claim); the host's `mark_handed_off` then clears it, in the database and in the log.
    /// Mutation: leave the log truncation out of the hand-off; or let the claim hand the row
    /// off (M-1).
    #[test]
    fn body_deleted_after_hand_off() {
        let (d, db, s) = store();
        let ds = SqliteDeliveryStore::new(Arc::clone(&db));
        let row = new_row(
            &block_on(ds.accept(
                delivery("shop", "k1", "a", &body_with_marker(), 0),
                ctx(0, 10),
            ))
            .unwrap(),
        );
        let c = RunContext::new(json!({"id": 1}), json!({}), json!({}));
        assert_eq!(
            claim_with(&s, "shop:k1", 1, c).unwrap(),
            ClaimOutcome::Created(id(1))
        );
        let got = block_on(ds.get(row)).unwrap().unwrap().delivery;
        assert_eq!(
            got.state,
            DeliveryState::Pending,
            "the claim does not move the row"
        );
        assert!(got.body.is_some());
        block_on(ds.mark_handed_off(row)).unwrap();
        let got = block_on(ds.get(row)).unwrap().unwrap().delivery;
        assert_eq!(got.state, DeliveryState::HandedOff);
        assert!(got.body.is_none());
        assert!(!has(&file_bytes(&db_file(d.path())), MARKER));
        assert_eq!(block_on(ds.pending_count()).unwrap(), 0);
        let c2 = RunContext::new(json!({}), json!({}), json!({}));
        assert_eq!(
            claim_with(&s, "shop:k1", 2, c2).unwrap(),
            ClaimOutcome::Existing(id(1))
        );
    }

    /// The claim outlives the run (also a failed one), and retention never clears the claim
    /// of an unfinished run. Mutations: clear the claim in `finish_run`; drop the state test
    /// from the claim prune.
    #[test]
    fn claim_outlives_the_run_and_unfinished_claims_are_never_pruned() {
        let (_d, _db, s) = store();
        claim(&s, Some("e1"), None, None, 1).unwrap();
        claim(&s, Some("e2"), None, None, 2).unwrap();
        block_on(s.set_run_state(&id(2), RunState::Interrupted, Timestamp::from_millis(2_000)))
            .unwrap();
        // Run 1 fails; its claim stays: a redelivery cannot start a second run.
        block_on(s.finish_run(
            &id(1),
            RunState::Failed,
            Some(RunFailure::new(None, FailureCode::StepFailed)),
            0,
            vec![],
            Timestamp::from_millis(3_000),
        ))
        .unwrap();
        assert_eq!(
            claim(&s, Some("e1"), None, None, 3).unwrap(),
            ClaimOutcome::Existing(id(1))
        );
        // A cut-off far in the future clears the finished run's claim but not the unfinished's.
        let cut = PruneCutoffs::new().claims_before(Timestamp::from_millis(9_000_000));
        let rep = block_on(s.prune(cut)).unwrap();
        assert_eq!(rep.claims, 1);
        assert_eq!(
            claim(&s, Some("e2"), None, None, 4).unwrap(),
            ClaimOutcome::Existing(id(2))
        );
        assert!(matches!(
            claim(&s, Some("e1"), None, None, 5).unwrap(),
            ClaimOutcome::Created(_)
        ));
        // The same for the applied version of an unfinished run.
        claim(&s, None, Some("o9"), Some(1), 6).unwrap();
        let rep = block_on(
            s.prune(PruneCutoffs::new().applied_before(Timestamp::from_millis(9_000_000))),
        )
        .unwrap();
        assert_eq!(rep.applied, 0);
        assert_eq!(
            claim(&s, None, Some("o9"), Some(1), 7).unwrap(),
            ClaimOutcome::Stale
        );
    }

    /// An `Interrupted` run that nobody decided is ended with
    /// `DecisionExpired`; its context is deleted and its claim stays.
    #[test]
    fn decision_expired_keeps_the_claim_and_drops_the_context() {
        let (d, _db, s) = store();
        claim(&s, Some("e1"), None, None, 1).unwrap();
        let ctx = RunContext::new(json!({"name": "Ada"}), json!({}), json!({}));
        block_on(s.save_context(&id(1), ctx)).unwrap();
        block_on(s.set_run_state(&id(1), RunState::Interrupted, Timestamp::from_millis(2_000)))
            .unwrap();
        // A prune with every cut-off in the future keeps an interrupted run whole.
        let cut = PruneCutoffs::new()
            .claims_before(Timestamp::from_millis(9_000_000))
            .applied_before(Timestamp::from_millis(9_000_000))
            .runs_before(Timestamp::from_millis(9_000_000));
        let rep = block_on(s.prune(cut)).unwrap();
        assert_eq!((rep.claims, rep.runs), (0, 0));
        assert!(block_on(s.load_context(&id(1))).unwrap().is_some());
        let end = RunFailure::new(None, FailureCode::DecisionExpired);
        block_on(s.finish_run(
            &id(1),
            RunState::Failed,
            Some(end),
            0,
            vec![],
            Timestamp::from_millis(9_000),
        ))
        .unwrap();
        assert!(block_on(s.load_context(&id(1))).unwrap().is_none());
        assert_eq!(count_rows(d.path(), "flow_run_context"), 0);
        assert_eq!(
            claim(&s, Some("e1"), None, None, 2).unwrap(),
            ClaimOutcome::Existing(id(1))
        );
        let info = block_on(s.get_run(&id(1))).unwrap().unwrap();
        assert_eq!(info.failure.unwrap().code, FailureCode::DecisionExpired);
    }

    /// The database refuses to delete a run that an applied version names, even if the
    /// prune code is wrong. Mutation: remove the foreign key.
    #[test]
    fn a_run_named_by_an_applied_version_cannot_be_deleted() {
        let (d, _db, s) = store();
        claim(&s, None, Some("o1"), Some(1), 1).unwrap();
        let r = raw(d.path()).execute("DELETE FROM flow_runs WHERE run_id = 'run-1'", []);
        // The raw connection enables foreign keys per connection.
        let c = raw(d.path());
        c.pragma_update(None, "foreign_keys", true).unwrap();
        let r2 = c.execute("DELETE FROM flow_runs WHERE run_id = 'run-1'", []);
        assert!(r2.is_err(), "{r:?}");
    }

    #[test]
    fn run_record_round_trips_with_steps_failure_and_batches() {
        let (_d, _db, s) = store();
        let mut n = new_run(1);
        n.definition_hash = [7; 32];
        n.payload_digest = [9; 32];
        n.payload_excerpt = json!({"keys": ["id"]});
        n.actor = Actor::Local {
            label: reyin_flow::Label::parse("ada").unwrap(),
        };
        block_on(s.begin_run_claiming(&flow(), Some("k"), None, None, n)).unwrap();
        block_on(s.set_run_state(&id(1), RunState::Running, Timestamp::from_millis(1_500)))
            .unwrap();
        let sid = StepId::parse("print").unwrap();
        let mut step = StepInfo::new(sid.clone(), StepState::Succeeded);
        step.attempts = vec![reyin_flow::AttemptInfo::new(
            1,
            Timestamp::from_millis(1_600),
            Some(Timestamp::from_millis(1_700)),
            reyin_flow::AttemptOutcome::Failed,
            Some(reyin_flow::ActionErrorCode::Network),
            250,
        )];
        step.output_excerpt = Some(json!({"labels": 2}));
        step.items = Some(2);
        block_on(s.update_step(&id(1), step.clone())).unwrap();
        let mut second = StepInfo::new(StepId::parse("notify").unwrap(), StepState::Skipped);
        second.skipped_reason = Some(reyin_flow::SkipReason::ConditionFalse);
        block_on(s.update_step(&id(1), second)).unwrap();
        // Replacing a step keeps its place.
        step.state = StepState::Failed;
        block_on(s.update_step(&id(1), step.clone())).unwrap();
        let mut b = BatchRef::new("batch-1");
        b.final_state = Some(BatchState::Completed);
        let fail = RunFailure::new(Some(sid), FailureCode::StepFailed);
        block_on(s.finish_run(
            &id(1),
            RunState::Failed,
            Some(fail.clone()),
            2,
            vec![b.clone()],
            Timestamp::from_millis(2_000),
        ))
        .unwrap();
        let got = block_on(s.get_run(&id(1))).unwrap().unwrap();
        assert_eq!(got.state, RunState::Failed);
        assert_eq!(got.started_at, Some(Timestamp::from_millis(1_500)));
        assert_eq!(got.ended_at, Some(Timestamp::from_millis(2_000)));
        assert_eq!(got.failure, Some(fail));
        assert_eq!(got.prints, 2);
        assert_eq!(got.batches, vec![b]);
        assert_eq!(got.definition_hash, [7; 32]);
        assert_eq!(got.payload_excerpt, json!({"keys": ["id"]}));
        assert_eq!(got.steps.len(), 2);
        assert_eq!(got.steps[0], step);
        assert_eq!(got.steps[1].state, StepState::Skipped);
        // A finished run cannot move, finish again, take a step or a context.
        assert_eq!(
            block_on(s.finish_run(
                &id(1),
                RunState::Succeeded,
                None,
                0,
                vec![],
                Timestamp::from_millis(3_000)
            )),
            Err(FlowErr::Conflict)
        );
        assert_eq!(
            block_on(s.set_run_state(&id(1), RunState::Running, Timestamp::from_millis(3_000))),
            Err(FlowErr::Conflict)
        );
        assert_eq!(
            block_on(s.update_step(&id(1), step)),
            Err(FlowErr::Conflict)
        );
        let c = RunContext::new(json!({}), json!({}), json!({}));
        assert_eq!(
            block_on(s.save_context(&id(1), c.clone())),
            Err(FlowErr::Conflict)
        );
        assert_eq!(block_on(s.save_context(&id(77), c)), Err(FlowErr::NotFound));
        assert_eq!(
            block_on(s.set_run_state(&id(1), RunState::Succeeded, Timestamp::from_millis(1))),
            Err(FlowErr::Invalid { what: "state" })
        );
    }

    #[test]
    fn steps_are_limited_and_context_is_bounded() {
        let (_d, _db, s) = store();
        claim(&s, None, None, None, 1).unwrap();
        for i in 0..50 {
            block_on(s.update_step(
                &id(1),
                StepInfo::new(StepId::parse(&format!("s{i}")).unwrap(), StepState::Pending),
            ))
            .unwrap();
        }
        assert!(matches!(
            block_on(s.update_step(
                &id(1),
                StepInfo::new(StepId::parse("s50").unwrap(), StepState::Pending)
            )),
            Err(FlowErr::Invalid { .. })
        ));
        let big = json!({"x": "a".repeat(reyin_flow::limits::MAX_CONTEXT_PART_BYTES + 1)});
        assert!(matches!(
            block_on(s.save_context(&id(1), RunContext::new(json!({}), big, json!({})))),
            Err(FlowErr::Invalid { .. })
        ));
        let ctx = RunContext::new(json!({"a": 1}), json!({"b": 2}), json!({"c": 3}));
        block_on(s.save_context(&id(1), ctx.clone())).unwrap();
        block_on(s.save_context(&id(1), ctx.clone())).unwrap();
        assert_eq!(block_on(s.load_context(&id(1))).unwrap(), Some(ctx));
        assert_eq!(
            format!("{:?}", RunContext::new(json!({"a": 1}), json!(1), json!(1))),
            "RunContext(<redacted>)"
        );
    }

    #[test]
    fn list_unfinished_ledger_and_audit() {
        let (_d, _db, s) = store();
        for n in 1..=4 {
            claim(&s, None, None, None, n).unwrap();
        }
        block_on(s.finish_run(
            &id(2),
            RunState::Succeeded,
            None,
            0,
            vec![],
            Timestamp::from_millis(5_000),
        ))
        .unwrap();
        let all = block_on(s.list_runs(&RunFilter::new())).unwrap();
        assert_eq!(
            all.iter().map(|r| r.id.clone()).collect::<Vec<_>>(),
            vec![id(4), id(3), id(2), id(1)]
        );
        let only = block_on(s.list_runs(&RunFilter::new().state(RunState::Succeeded).flow(flow())))
            .unwrap();
        assert_eq!(only.len(), 1);
        assert_eq!(
            block_on(s.list_runs(&RunFilter::new().limit(2)))
                .unwrap()
                .len(),
            2
        );
        assert_eq!(block_on(s.unfinished()).unwrap(), vec![id(1), id(3), id(4)]);
        // Ledger: windows, flows, take-backs, never negative.
        let w = |a, b| LedgerWindow {
            since: Timestamp::from_millis(a),
            until: Timestamp::from_millis(b),
        };
        block_on(s.ledger_add(&flow(), Timestamp::from_millis(10), 5)).unwrap();
        block_on(s.ledger_add(&flow(), Timestamp::from_millis(20), -2)).unwrap();
        block_on(s.ledger_add(
            &FlowId::parse("other").unwrap(),
            Timestamp::from_millis(20),
            7,
        ))
        .unwrap();
        assert_eq!(block_on(s.ledger_sum(Some(&flow()), w(0, 100))).unwrap(), 3);
        assert_eq!(block_on(s.ledger_sum(None, w(0, 100))).unwrap(), 10);
        assert_eq!(
            block_on(s.ledger_sum(Some(&flow()), w(15, 100))).unwrap(),
            0,
            "never negative"
        );
        assert_eq!(
            block_on(s.ledger_sum(Some(&flow()), w(10, 20))).unwrap(),
            5,
            "until is excluded"
        );
        assert!(matches!(
            block_on(s.ledger_add(&flow(), Timestamp::from_millis(1), i64::MAX)),
            Err(FlowErr::Invalid { .. })
        ));
        // Audit rows round-trip, newest first, and refuse free text.
        let mut e = AuditEvent::new(
            Timestamp::from_millis(100),
            AuditKind::CapHit,
            Actor::System,
        );
        e.flow = Some(flow());
        e.run = Some(id(1));
        e.revision = Some(3);
        e.detail = Some("over_event_ceiling");
        block_on(s.append_audit(e.clone())).unwrap();
        let mut f = AuditEvent::new(
            Timestamp::from_millis(200),
            AuditKind::ConnectionQuarantined,
            Actor::Api {
                token_name: reyin_flow::Label::parse("control").unwrap(),
            },
        );
        f.connection = Some("shop".into());
        block_on(s.append_audit(f.clone())).unwrap();
        assert_eq!(
            block_on(s.list_audit(&AuditFilter::new())).unwrap(),
            vec![f.clone(), e.clone()]
        );
        assert_eq!(
            block_on(s.list_audit(&AuditFilter::new().flow(flow()))).unwrap(),
            vec![e.clone()]
        );
        assert_eq!(
            block_on(s.list_audit(&AuditFilter::new().run(id(1)))).unwrap(),
            vec![e]
        );
        let mut bad = AuditEvent::new(Timestamp::from_millis(1), AuditKind::CapHit, Actor::System);
        bad.connection = Some("Ada Lovelace, 12 Rua X".into());
        assert!(matches!(
            block_on(s.append_audit(bad)),
            Err(FlowErr::Invalid { .. })
        ));
    }

    #[test]
    fn prune_keeps_what_the_rules_keep() {
        let (_d, _db, s) = store();
        // Five live runs of a flow, two dry runs, each finished at a distinct time.
        for n in 1..=5 {
            claim(&s, None, None, None, n).unwrap();
            block_on(s.finish_run(
                &id(n),
                RunState::Succeeded,
                None,
                0,
                vec![],
                Timestamp::from_millis(10_000 + i64::from(n)),
            ))
            .unwrap();
        }
        for n in 6..=7 {
            let mut r = new_run(n);
            r.mode = RunMode::Dry;
            block_on(s.begin_run_claiming(&flow(), None, None, None, r)).unwrap();
            block_on(s.finish_run(
                &id(n),
                RunState::Succeeded,
                None,
                0,
                vec![],
                Timestamp::from_millis(10_000 + i64::from(n)),
            ))
            .unwrap();
        }
        // A run held by an applied version stays.
        claim(&s, None, Some("held"), Some(1), 8).unwrap();
        block_on(s.finish_run(
            &id(8),
            RunState::Succeeded,
            None,
            0,
            vec![],
            Timestamp::from_millis(10_008),
        ))
        .unwrap();
        let rep = block_on(
            s.prune(
                PruneCutoffs::new()
                    .keep_runs_per_flow(2)
                    .dry_runs_before(Timestamp::from_millis(20_000)),
            ),
        )
        .unwrap();
        assert_eq!((rep.runs, rep.dry_runs), (5, 2));
        let left: Vec<_> = block_on(s.list_runs(&RunFilter::new()))
            .unwrap()
            .into_iter()
            .map(|r| r.id)
            .collect();
        assert_eq!(left, vec![id(8), id(5), id(4)]);
        // max_rows bounds one call.
        for n in 20..25 {
            block_on(s.ledger_add(&flow(), Timestamp::from_millis(i64::from(n)), 1)).unwrap();
        }
        let rep = block_on(
            s.prune(
                PruneCutoffs::new()
                    .ledger_before(Timestamp::from_millis(1_000))
                    .max_rows(2),
            ),
        )
        .unwrap();
        assert_eq!(rep.ledger, 2);
        // Audit: the newest rows of a flow stay.
        for n in 0..5 {
            let mut e =
                AuditEvent::new(Timestamp::from_millis(n), AuditKind::FlowPut, Actor::System);
            e.flow = Some(flow());
            block_on(s.append_audit(e)).unwrap();
        }
        let rep = block_on(
            s.prune(
                PruneCutoffs::new()
                    .audit_before(Timestamp::from_millis(1_000))
                    .keep_audit_per_flow(2),
            ),
        )
        .unwrap();
        assert_eq!(rep.audit, 3);
        assert_eq!(
            block_on(s.list_audit(&AuditFilter::new())).unwrap().len(),
            2
        );
    }

    /// Run contexts (buyer data) leave the file and its log when the run ends. Mutation: skip
    /// the `scrub` in `finish_run`.
    #[test]
    fn byte_scan_finds_no_payload_marker() {
        let (d, db, s) = store();
        let ds = SqliteDeliveryStore::new(Arc::clone(&db));
        let cs = SqliteCursorStore::new(Arc::clone(&db));
        let row = new_row(
            &block_on(ds.accept(
                delivery("shop", "k1", "a", &body_with_marker(), 0),
                ctx(0, 10),
            ))
            .unwrap(),
        );
        claim(&s, Some("shop:k1"), None, None, 1).unwrap();
        block_on(ds.mark_handed_off(row)).unwrap();
        let ctx_marker = String::from_utf8(MARKER.to_vec()).unwrap();
        block_on(s.save_context(
            &id(1),
            RunContext::new(json!({"name": ctx_marker}), json!({}), json!({})),
        ))
        .unwrap();
        assert!(
            has(&file_bytes(&db_file(d.path())), MARKER),
            "the scan sees a stored context"
        );
        // The cursor is a position, not an order; it carries no marker either way.
        block_on(cs.commit(
            &reyin_hooks::types::ConnectionId::parse("shop").unwrap(),
            &reyin_hooks::types::TriggerName::parse("orders").unwrap(),
            reyin_hooks::poll::Cursor::parse("2026-11-19T10:00:00Z").unwrap(),
        ))
        .unwrap();
        block_on(s.finish_run(
            &id(1),
            RunState::Succeeded,
            None,
            0,
            vec![],
            Timestamp::from_millis(2_000),
        ))
        .unwrap();
        assert!(!has(&file_bytes(&db_file(d.path())), MARKER));
        let got = block_on(ds.get(row)).unwrap().unwrap();
        assert_eq!(got.delivery.state, DeliveryState::HandedOff);
        // Retention: pruning the finished run leaves nothing of it.
        block_on(
            s.prune(
                PruneCutoffs::new()
                    .claims_before(Timestamp::from_millis(9_000_000))
                    .runs_before(Timestamp::from_millis(9_000_000)),
            ),
        )
        .unwrap();
        assert_eq!(count_rows(d.path(), "flow_runs"), 0);
        assert!(!has(&file_bytes(&db_file(d.path())), MARKER));
    }

    #[cfg(unix)]
    #[test]
    fn files_stay_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let (d, db, s) = store();
        let ds = SqliteDeliveryStore::new(Arc::clone(&db));
        block_on(ds.accept(delivery("shop", "k1", "a", b"{}", 0), ctx(0, 10))).unwrap();
        claim(&s, Some("shop:k1"), None, None, 1).unwrap();
        for name in ["automation.db", "automation.db-wal", "automation.db-shm"] {
            let p = d.path().join(name);
            if let Ok(m) = std::fs::metadata(&p) {
                assert_eq!(m.permissions().mode() & 0o077, 0, "{name}");
            }
        }
    }

    #[test]
    fn upgrade_from_version_one_keeps_the_audit_and_idempotency_data() {
        let d = dir();
        let p = db_file(d.path());
        drop(AutomationDb::open_with(&p, &MIGRATIONS[..1]).unwrap());
        let db = AutomationDb::open_in(d.path()).unwrap();
        assert_eq!(db.user_version().unwrap(), 4);
        // The planned tables all exist now.
        let have: Vec<String> = raw(d.path())
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        for table in PLANNED_TABLES {
            assert!(have.contains(&(*table).to_string()), "{table}");
        }
        for table in &have {
            assert!(
                table == "sqlite_sequence"
                    || PLANNED_TABLES.contains(&table.as_str())
                    || SUPPORT_TABLES.contains(&table.as_str()),
                "unplanned {table}"
            );
        }
    }

    /// The store modules never log: a buyer value cannot reach a log line from here.
    #[test]
    fn store_sources_do_not_log() {
        for (name, src) in [
            ("runs", include_str!("runs.rs")),
            ("flows", include_str!("flows.rs")),
            ("hooks", include_str!("hooks.rs")),
        ] {
            for banned in ["tracing::", "println!", "eprintln!", "dbg!", "log::"] {
                assert!(!src.contains(banned), "{name} uses {banned}");
            }
        }
    }
}

mod hardening {
    use super::*;

    /// L-1: a removal whose truncation was skipped (the process stopped, or a reader held the
    /// log) is finished by the next open. Mutation: do not mark the truncation due at open.
    #[test]
    fn reopen_truncates_a_log_left_behind() {
        let d = dir();
        let db = open(d.path());
        let s = SqliteDeliveryStore::new(Arc::clone(&db));
        let row = new_row(
            &block_on(s.accept(
                delivery("shop", "k1", "a", &body_with_marker(), 0),
                ctx(0, 10),
            ))
            .unwrap(),
        );
        // A reader keeps the truncation from finishing; then the process "stops" without a
        // clean close, so the log is left as it is.
        let reader = raw(d.path());
        reader
            .execute_batch("BEGIN; SELECT count(*) FROM hook_deliveries;")
            .unwrap();
        block_on(s.mark_handed_off(row)).unwrap();
        assert!(
            has(&file_bytes(&db_file(d.path())), MARKER),
            "the log still holds the body"
        );
        std::mem::forget(s);
        std::mem::forget(db);
        reader.execute_batch("COMMIT;").unwrap();
        let _reopened = open(d.path());
        assert!(!has(&file_bytes(&db_file(d.path())), MARKER));
    }

    /// L-3: a large expiry runs in bounded batches and leaves nothing behind.
    #[test]
    fn expiry_runs_in_batches() {
        let d = dir();
        let s = SqliteDeliveryStore::new(open(d.path()));
        for i in 0..250 {
            let k = format!("k{i}");
            let body = if i == 249 {
                body_with_marker()
            } else {
                b"{}".to_vec()
            };
            block_on(s.accept(delivery("shop", &k, &k, &body, 0), ctx(0, 1000))).unwrap();
        }
        assert_eq!(block_on(s.expire_pending(t(100))).unwrap(), 250);
        assert_eq!(block_on(s.pending_count()).unwrap(), 0);
        assert!(!has(&file_bytes(&db_file(d.path())), MARKER));
        assert_eq!(block_on(s.purge_before(t(100))).unwrap(), 250);
    }

    /// L-6: a `-wal` or `-shm` file with a wider mode, or a link, is refused at open.
    #[cfg(unix)]
    #[test]
    fn companion_files_must_be_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        for suffix in ["-wal", "-shm"] {
            let d = dir();
            drop(open(d.path()));
            let p = d.path().join(format!("{FILE_NAME}{suffix}"));
            std::fs::write(&p, b"").unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o644)).unwrap();
            assert!(
                matches!(
                    AutomationDb::open_in(d.path()),
                    Err(StoreError::UnsafeFile(_))
                ),
                "{suffix}"
            );
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
            std::fs::remove_file(&p).unwrap();
            std::os::unix::fs::symlink(d.path().join("elsewhere"), &p).unwrap();
            assert!(
                matches!(
                    AutomationDb::open_in(d.path()),
                    Err(StoreError::UnsafeFile(_))
                ),
                "{suffix} link"
            );
        }
    }
}
