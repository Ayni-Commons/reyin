//! Conformance tests of `RunStore` on the in-memory store: claim semantics, races, crash
//! safety, limits and the bookkeeping calls.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Barrier};
use std::thread;

use reyin_flow::testing::{ClaimStage, FailMode, MemoryRunStore, block_on};
use reyin_flow::{
    Actor, BatchRef, ClaimOutcome, EventVersion, FailureCode, FlowId, LedgerWindow, NewRun,
    PruneCutoffs, RunContext, RunFailure, RunFilter, RunId, RunMode, RunState, RunStore, StepId,
    StepInfo, StepState, StoreError, Timestamp, limits,
};
use serde_json::json;

fn flow() -> FlowId {
    FlowId::parse("shop-labels").unwrap()
}

fn run(n: u32) -> NewRun {
    NewRun::new(
        RunId::parse(&format!("run-{n}")).unwrap(),
        flow(),
        1,
        RunMode::Live,
        Actor::System,
        Timestamp::from_millis(1_000 + i64::from(n)),
    )
}

fn claim(
    s: &MemoryRunStore,
    dedupe: Option<&str>,
    business: Option<&str>,
    version: Option<u64>,
    n: u32,
) -> Result<ClaimOutcome, StoreError> {
    let f = flow();
    block_on(s.begin_run_claiming(&f, dedupe, business, version.map(EventVersion), run(n)))
}

fn id(n: u32) -> RunId {
    RunId::parse(&format!("run-{n}")).unwrap()
}

#[test]
fn dedupe_key_claims_once() {
    let s = MemoryRunStore::new();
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
    assert_eq!(s.snapshot().runs, 2);
    s.check_invariants().unwrap();
    // The same key for another flow is a different claim.
    let other = FlowId::parse("other-flow").unwrap();
    let mut n = run(9);
    n.flow = other.clone();
    let r = block_on(s.begin_run_claiming(&other, Some("id:1"), None, None, n)).unwrap();
    assert_eq!(r, ClaimOutcome::Created(id(9)));
}

#[test]
fn no_keys_means_a_run_every_time() {
    let s = MemoryRunStore::new();
    assert!(matches!(
        claim(&s, None, None, None, 1).unwrap(),
        ClaimOutcome::Created(_)
    ));
    assert!(matches!(
        claim(&s, None, None, None, 2).unwrap(),
        ClaimOutcome::Created(_)
    ));
}

#[test]
fn natural_key_blocks_replay() {
    let s = MemoryRunStore::new();
    assert_eq!(
        claim(&s, Some("digest:a"), Some("order-1"), None, 1).unwrap(),
        ClaimOutcome::Created(id(1))
    );
    // Fresh delivery id, same order: no second run.
    assert_eq!(
        claim(&s, Some("digest:b"), Some("order-1"), None, 2).unwrap(),
        ClaimOutcome::Stale
    );
    assert_eq!(s.snapshot().runs, 1);
    assert_eq!(s.snapshot().claims, 1, "a stale event leaves no claim");
}

#[test]
fn older_version_ignored() {
    let s = MemoryRunStore::new();
    assert_eq!(
        claim(&s, Some("a"), Some("order-1"), Some(5), 1).unwrap(),
        ClaimOutcome::Created(id(1))
    );
    assert_eq!(
        claim(&s, Some("b"), Some("order-1"), Some(4), 2).unwrap(),
        ClaimOutcome::Stale
    );
    assert_eq!(
        claim(&s, Some("c"), Some("order-1"), Some(5), 3).unwrap(),
        ClaimOutcome::Stale
    );
    assert_eq!(
        claim(&s, Some("d"), Some("order-1"), Some(6), 4).unwrap(),
        ClaimOutcome::Created(id(4))
    );
    // The applied version moved to 6.
    assert_eq!(
        claim(&s, Some("e"), Some("order-1"), Some(6), 5).unwrap(),
        ClaimOutcome::Stale
    );
    s.check_invariants().unwrap();
}

#[test]
fn unknown_versions_take_the_safer_reading() {
    let s = MemoryRunStore::new();
    claim(&s, Some("a"), Some("o"), None, 1).unwrap();
    // Stored version unknown, event has one: cannot compare, no run.
    assert_eq!(
        claim(&s, Some("b"), Some("o"), Some(9), 2).unwrap(),
        ClaimOutcome::Stale
    );
    claim(&s, Some("c"), Some("p"), Some(3), 3).unwrap();
    // Event version unknown, stored has one: no run.
    assert_eq!(
        claim(&s, Some("d"), Some("p"), None, 4).unwrap(),
        ClaimOutcome::Stale
    );
}

#[test]
fn echo_platform_loop_stops() {
    // A platform that re-fires the webhook on every write: 50 deliveries with new ids and
    // the same version make one run.
    let s = MemoryRunStore::new();
    let mut created = 0;
    for n in 1..=50 {
        let key = format!("id:{n}");
        if matches!(
            claim(&s, Some(&key), Some("order-7"), Some(3), n).unwrap(),
            ClaimOutcome::Created(_)
        ) {
            created += 1;
        }
    }
    assert_eq!(created, 1);
}

#[test]
fn failed_run_not_recreated() {
    let s = MemoryRunStore::new();
    claim(&s, Some("a"), Some("o"), Some(1), 1).unwrap();
    block_on(s.finish_run(
        &id(1),
        RunState::Failed,
        Some(RunFailure::new(None, FailureCode::StepFailed)),
        3,
        vec![],
        Timestamp::from_millis(2_000),
    ))
    .unwrap();
    // A redelivery and a reconcile poll with the same key and version create nothing.
    assert_eq!(
        claim(&s, Some("a"), Some("o"), Some(1), 2).unwrap(),
        ClaimOutcome::Existing(id(1))
    );
    assert_eq!(
        claim(&s, Some("z"), Some("o"), Some(1), 3).unwrap(),
        ClaimOutcome::Stale
    );
    s.check_invariants().unwrap();
}

#[test]
fn claim_checks_its_arguments() {
    let s = MemoryRunStore::new();
    let long = "k".repeat(limits::MAX_EVENT_KEY_BYTES + 1);
    assert!(matches!(
        claim(&s, Some(&long), None, None, 1),
        Err(StoreError::Invalid { .. })
    ));
    assert!(matches!(
        claim(&s, Some(""), None, None, 1),
        Err(StoreError::Invalid { .. })
    ));
    assert!(matches!(
        claim(&s, None, Some("a\nb"), None, 1),
        Err(StoreError::Invalid { .. })
    ));
    let max = "k".repeat(limits::MAX_EVENT_KEY_BYTES);
    assert!(claim(&s, Some(&max), None, None, 2).is_ok());
    // The flow of the call must be the flow of the run.
    let other = FlowId::parse("other").unwrap();
    let r = block_on(s.begin_run_claiming(&other, None, None, None, run(3)));
    assert!(matches!(r, Err(StoreError::Invalid { .. })));
    // An excerpt over the limit is refused before anything is stored.
    let mut big = run(4);
    big.payload_excerpt = json!("x".repeat(limits::MAX_EXCERPT_BYTES + 1));
    let f = flow();
    assert!(matches!(
        block_on(s.begin_run_claiming(&f, Some("big"), None, None, big)),
        Err(StoreError::Invalid { .. })
    ));
    // The same run id twice is a conflict.
    assert!(matches!(
        claim(&s, Some("other-key"), None, None, 2),
        Err(StoreError::Conflict)
    ));
    assert_eq!(s.snapshot().runs, 1);
    s.check_invariants().unwrap();
}

#[test]
fn version_without_business_key_is_refused() {
    let s = MemoryRunStore::new();
    assert!(matches!(
        claim(&s, Some("a"), None, Some(3), 1),
        Err(StoreError::Invalid { .. })
    ));
    assert_eq!(s.snapshot().runs, 0);
}

#[test]
fn error_messages_hold_no_key() {
    let s = MemoryRunStore::new();
    let e = claim(&s, Some(&"SECRET-KEY-VALUE\n".repeat(20)), None, None, 1).unwrap_err();
    assert!(!format!("{e} {e:?}").contains("SECRET"));
}

const THREADS: usize = 16;

fn race<F>(make: F) -> Vec<ClaimOutcome>
where
    F: Fn(usize) -> (Option<String>, Option<String>, Option<u64>) + Send + Sync + 'static,
{
    let s = Arc::new(MemoryRunStore::new());
    let go = Arc::new(Barrier::new(THREADS));
    let make = Arc::new(make);
    let hs: Vec<_> = (0..THREADS)
        .map(|i| {
            let (s, go, make) = (Arc::clone(&s), Arc::clone(&go), Arc::clone(&make));
            thread::spawn(move || {
                let (d, b, v) = make(i);
                let f = flow();
                go.wait();
                block_on(s.begin_run_claiming(
                    &f,
                    d.as_deref(),
                    b.as_deref(),
                    v.map(EventVersion),
                    run(u32::try_from(i).unwrap() + 1),
                ))
                .unwrap()
            })
        })
        .collect();
    let out: Vec<_> = hs.into_iter().map(|h| h.join().unwrap()).collect();
    s.check_invariants().unwrap();
    assert_eq!(
        s.snapshot().runs,
        out.iter()
            .filter(|o| matches!(o, ClaimOutcome::Created(_)))
            .count()
    );
    out
}

#[test]
fn concurrent_claims_on_one_business_key_one_winner() {
    for _ in 0..40 {
        let out = race(|i| (Some(format!("id:{i}")), Some("order-1".into()), Some(1)));
        let created = out
            .iter()
            .filter(|o| matches!(o, ClaimOutcome::Created(_)))
            .count();
        let stale = out.iter().filter(|o| **o == ClaimOutcome::Stale).count();
        assert_eq!(created, 1, "exactly one claim wins");
        assert_eq!(stale, THREADS - 1);
    }
}

#[test]
fn concurrent_claims_on_one_dedupe_key_one_winner() {
    for _ in 0..40 {
        let out = race(|_| (Some("id:same".into()), None, None));
        let winners: Vec<_> = out
            .iter()
            .filter_map(|o| {
                if let ClaimOutcome::Created(r) = o {
                    Some(r.clone())
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(winners.len(), 1);
        for o in &out {
            match o {
                ClaimOutcome::Created(_) => {}
                ClaimOutcome::Existing(r) => {
                    assert_eq!(r, &winners[0], "losers see the winner's run")
                }
                other => panic!("unexpected {other:?}"),
            }
        }
    }
}

#[test]
fn concurrent_claims_with_different_keys_all_win() {
    let out = race(|i| (Some(format!("id:{i}")), Some(format!("order-{i}")), Some(1)));
    assert!(out.iter().all(|o| matches!(o, ClaimOutcome::Created(_))));
}

#[test]
fn concurrent_versions_end_at_the_newest() {
    for _ in 0..20 {
        let s = Arc::new(MemoryRunStore::new());
        claim(&s, Some("seed"), Some("order-1"), Some(1), 100).unwrap();
        let go = Arc::new(Barrier::new(THREADS));
        let hs: Vec<_> = (0..THREADS)
            .map(|i| {
                let (s, go) = (Arc::clone(&s), Arc::clone(&go));
                thread::spawn(move || {
                    let f = flow();
                    go.wait();
                    let v = 2 + u64::try_from(i).unwrap();
                    block_on(s.begin_run_claiming(
                        &f,
                        Some(&format!("id:{i}")),
                        Some("order-1"),
                        Some(EventVersion(v)),
                        run(u32::try_from(i).unwrap() + 1),
                    ))
                    .unwrap()
                })
            })
            .collect();
        let out: Vec<_> = hs.into_iter().map(|h| h.join().unwrap()).collect();
        // The newest version always wins, whatever the order; every other one wins or is
        // stale, never anything else.
        assert!(
            matches!(out[THREADS - 1], ClaimOutcome::Created(_)),
            "the newest version always creates"
        );
        assert!(
            out.iter()
                .all(|o| matches!(o, ClaimOutcome::Created(_) | ClaimOutcome::Stale))
        );
        let top = 2 + u64::try_from(THREADS).unwrap() - 1;
        assert_eq!(
            claim(&s, Some("x"), Some("order-1"), Some(top), 200).unwrap(),
            ClaimOutcome::Stale
        );
        assert!(matches!(
            claim(&s, Some("y"), Some("order-1"), Some(top + 1), 201).unwrap(),
            ClaimOutcome::Created(_)
        ));
        s.check_invariants().unwrap();
    }
}

#[test]
fn a_failure_inside_the_transaction_leaves_nothing() {
    for stage in [
        ClaimStage::AfterRun,
        ClaimStage::AfterApplied,
        ClaimStage::AfterClaim,
        ClaimStage::BeforeCommit,
    ] {
        let s = MemoryRunStore::new();
        s.fail_at(stage, FailMode::Error);
        let e = claim(&s, Some("id:1"), Some("order-1"), Some(1), 1).unwrap_err();
        assert!(e.is_transient(), "{stage:?}");
        assert_eq!(
            s.snapshot().runs + s.snapshot().claims + s.snapshot().applied,
            0,
            "{stage:?}"
        );
        s.check_invariants().unwrap();
        // The same call, repeated, works exactly once.
        assert_eq!(
            claim(&s, Some("id:1"), Some("order-1"), Some(1), 1).unwrap(),
            ClaimOutcome::Created(id(1))
        );
        assert_eq!(
            claim(&s, Some("id:1"), Some("order-1"), Some(1), 2).unwrap(),
            ClaimOutcome::Existing(id(1))
        );
    }
}

#[test]
fn a_crash_inside_the_transaction_leaves_nothing() {
    for stage in [
        ClaimStage::AfterRun,
        ClaimStage::AfterApplied,
        ClaimStage::AfterClaim,
        ClaimStage::BeforeCommit,
    ] {
        let s = MemoryRunStore::new();
        // An earlier applied version that the crashed call would have replaced.
        claim(&s, Some("seed"), Some("order-1"), Some(1), 50).unwrap();
        s.fail_at(stage, FailMode::Panic);
        let r = catch_unwind(AssertUnwindSafe(|| {
            claim(&s, Some("id:1"), Some("order-1"), Some(2), 1)
        }));
        assert!(r.is_err(), "{stage:?} must panic");
        let snap = s.snapshot();
        assert_eq!(
            (snap.runs, snap.claims, snap.applied),
            (1, 1, 1),
            "{stage:?}"
        );
        s.check_invariants().unwrap();
        // The old applied version (1) is back: version 2 now creates, version 1 does not.
        assert_eq!(
            claim(&s, Some("n"), Some("order-1"), Some(1), 2).unwrap(),
            ClaimOutcome::Stale
        );
        assert_eq!(
            claim(&s, Some("m"), Some("order-1"), Some(2), 3).unwrap(),
            ClaimOutcome::Created(id(3))
        );
    }
}

#[test]
fn a_dropped_future_does_nothing() {
    let s = MemoryRunStore::new();
    let f = flow();
    let fut = s.begin_run_claiming(&f, Some("id:1"), Some("o"), None, run(1));
    drop(fut);
    assert_eq!(s.snapshot().runs, 0);
    // A future that was polled to the end did everything.
    assert!(matches!(
        claim(&s, Some("id:1"), Some("o"), None, 1).unwrap(),
        ClaimOutcome::Created(_)
    ));
    let snap = s.snapshot();
    assert_eq!((snap.runs, snap.claims, snap.applied), (1, 1, 1));
}

#[test]
fn run_lifecycle_and_context() {
    let s = MemoryRunStore::new();
    claim(&s, Some("a"), None, None, 1).unwrap();
    let r = id(1);
    let at = Timestamp::from_millis(5_000);
    block_on(s.set_run_state(&r, RunState::Running, at)).unwrap();
    let info = block_on(s.get_run(&r)).unwrap().unwrap();
    assert_eq!((info.state, info.started_at), (RunState::Running, Some(at)));
    assert_eq!(block_on(s.unfinished()).unwrap(), vec![r.clone()]);

    let step = step_started("s1");
    block_on(s.update_step(&r, step.clone())).unwrap();
    let mut done = step;
    done.state = StepState::Succeeded;
    block_on(s.update_step(&r, done)).unwrap();
    let info = block_on(s.get_run(&r)).unwrap().unwrap();
    assert_eq!(info.steps.len(), 1);
    assert_eq!(info.steps[0].state, StepState::Succeeded);

    let ctx = RunContext::new(json!({"order": 1}), json!({}), json!({"s1": {"ok": true}}));
    block_on(s.save_context(&r, ctx.clone())).unwrap();
    assert_eq!(block_on(s.load_context(&r)).unwrap(), Some(ctx));
    assert!(!format!("{:?}", block_on(s.load_context(&r)).unwrap()).contains("order"));
    s.check_invariants().unwrap();

    // A terminal state is not a state to move to, and a run finishes once.
    assert!(matches!(
        block_on(s.set_run_state(&r, RunState::Succeeded, at)),
        Err(StoreError::Invalid { .. })
    ));
    block_on(s.finish_run(
        &r,
        RunState::Succeeded,
        None,
        2,
        vec![BatchRef::new("batch-1")],
        at,
    ))
    .unwrap();
    assert_eq!(
        block_on(s.load_context(&r)).unwrap(),
        None,
        "context deleted at the terminal step"
    );
    assert!(matches!(
        block_on(s.finish_run(&r, RunState::Failed, None, 0, vec![], at)),
        Err(StoreError::Conflict)
    ));
    assert!(matches!(
        block_on(s.set_run_state(&r, RunState::Running, at)),
        Err(StoreError::Conflict)
    ));
    assert!(matches!(
        block_on(s.save_context(&r, RunContext::new(json!(1), json!(1), json!(1)))),
        Err(StoreError::Conflict)
    ));
    assert!(block_on(s.unfinished()).unwrap().is_empty());
    let info = block_on(s.get_run(&r)).unwrap().unwrap();
    assert_eq!(
        (info.state, info.prints, info.ended_at),
        (RunState::Succeeded, 2, Some(at))
    );
    assert!(block_on(s.get_run(&id(99))).unwrap().is_none());
    s.check_invariants().unwrap();
}

fn step_started(id: &str) -> StepInfo {
    StepInfo::new(StepId::parse(id).unwrap(), StepState::Running)
}

#[test]
fn context_limits() {
    let s = MemoryRunStore::new();
    claim(&s, None, None, None, 1).unwrap();
    let big = json!("x".repeat(limits::MAX_CONTEXT_PART_BYTES + 1));
    let r = block_on(s.save_context(&id(1), RunContext::new(json!({}), big, json!({}))));
    assert!(matches!(r, Err(StoreError::Invalid { .. })));
    let r = block_on(s.save_context(&id(2), RunContext::new(json!({}), json!({}), json!({}))));
    assert!(matches!(r, Err(StoreError::NotFound)));
}

#[test]
fn ledger_windows_and_reservations() {
    let s = MemoryRunStore::new();
    let f = flow();
    let g = FlowId::parse("other-flow").unwrap();
    let t = Timestamp::from_millis;
    block_on(s.ledger_add(&f, t(100), 10)).unwrap();
    block_on(s.ledger_add(&f, t(200), 5)).unwrap();
    block_on(s.ledger_add(&g, t(150), 7)).unwrap();
    let w = |a, b| LedgerWindow {
        since: t(a),
        until: t(b),
    };
    assert_eq!(block_on(s.ledger_sum(Some(&f), w(0, 1000))).unwrap(), 15);
    assert_eq!(block_on(s.ledger_sum(None, w(0, 1000))).unwrap(), 22);
    assert_eq!(
        block_on(s.ledger_sum(Some(&f), w(101, 200))).unwrap(),
        0,
        "until is excluded"
    );
    assert_eq!(block_on(s.ledger_sum(Some(&f), w(100, 201))).unwrap(), 15);
    // Taking back a reservation, and never going below zero.
    block_on(s.ledger_add(&f, t(210), -3)).unwrap();
    assert_eq!(block_on(s.ledger_sum(Some(&f), w(0, 1000))).unwrap(), 12);
    block_on(s.ledger_add(&f, t(220), -100)).unwrap();
    assert_eq!(block_on(s.ledger_sum(Some(&f), w(0, 1000))).unwrap(), 0);
}

#[test]
fn prune_keeps_runs_a_claim_still_names() {
    let s = MemoryRunStore::new();
    claim(&s, Some("a"), Some("o1"), Some(1), 1).unwrap();
    claim(&s, None, None, None, 2).unwrap();
    for n in [1, 2] {
        block_on(s.finish_run(
            &id(n),
            RunState::Succeeded,
            None,
            0,
            vec![],
            Timestamp::from_millis(2_000),
        ))
        .unwrap();
    }
    let t = Timestamp::from_millis;
    let cut = PruneCutoffs::new().runs_before(t(10_000));
    let rep = block_on(s.prune(cut)).unwrap();
    assert_eq!(rep.runs, 1, "only the run no claim names");
    assert_eq!(
        claim(&s, Some("b"), Some("o1"), Some(1), 3).unwrap(),
        ClaimOutcome::Stale
    );
    // Once the claim and the applied version are pruned too, the run can go.
    let cut = PruneCutoffs::new()
        .claims_before(t(10_000))
        .applied_before(t(10_000))
        .runs_before(t(10_000));
    let rep = block_on(s.prune(cut)).unwrap();
    assert_eq!((rep.claims, rep.applied, rep.runs), (1, 1, 1));
    assert_eq!(s.snapshot().runs, 0);
    s.check_invariants().unwrap();
    // A run that is not finished is never pruned.
    claim(&s, None, None, None, 4).unwrap();
    let rep = block_on(s.prune(PruneCutoffs::new().runs_before(t(i64::MAX)))).unwrap();
    assert_eq!(rep.runs, 0);
}

#[test]
fn list_runs_filters_and_orders() {
    let s = MemoryRunStore::new();
    for n in 1..=5 {
        claim(&s, None, None, None, n).unwrap();
    }
    block_on(s.set_run_state(&id(2), RunState::Running, Timestamp::from_millis(1))).unwrap();
    let all = block_on(s.list_runs(&RunFilter::new())).unwrap();
    assert_eq!(
        all.iter()
            .map(|r| r.id.as_str().to_owned())
            .collect::<Vec<_>>(),
        ["run-5", "run-4", "run-3", "run-2", "run-1"]
    );
    let f = RunFilter::new().state(RunState::Running);
    assert_eq!(block_on(s.list_runs(&f)).unwrap().len(), 1);
    let f = RunFilter::new().limit(2);
    assert_eq!(block_on(s.list_runs(&f)).unwrap().len(), 2);
    assert_eq!(block_on(s.unfinished()).unwrap().len(), 5);
}

/// The engine's adoption race relies on this: once a run is terminal, a late writer (an
/// engine that read the run as `Queued` a moment before) is refused and stops.
#[test]
fn terminal_run_refuses_state_and_context_writes() {
    let s = MemoryRunStore::new();
    claim(&s, Some("id:1"), None, None, 1).unwrap();
    let r = id(1);
    let at = Timestamp::from_millis(5);
    block_on(s.finish_run(&r, RunState::Succeeded, None, 0, vec![], at)).unwrap();
    assert!(matches!(
        block_on(s.set_run_state(&r, RunState::Running, at)),
        Err(StoreError::Conflict)
    ));
    assert!(matches!(
        block_on(s.save_context(&r, RunContext::new(json!(1), json!(1), json!(1)))),
        Err(StoreError::Conflict)
    ));
    assert!(matches!(
        block_on(s.update_step(
            &r,
            StepInfo::new(StepId::parse("a").unwrap(), StepState::Running)
        )),
        Err(StoreError::Conflict)
    ));
}
