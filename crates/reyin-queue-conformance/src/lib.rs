//! Conformance tests of the print queue contract (`reyin_model::queue`, behaviours Q1 to
//! Q19). Every owner of the contract runs the same tests
//! (Q14) through a [`Harness`]: the queue, a scripted fake printer per printer id and a
//! restart.
//!
//! Each test is an async function named after its behaviour id (`q01_…` to `q19_…`) that
//! returns an [`Outcome`]. A test is skipped only when the owner's `capabilities()` says the
//! feature is missing; [`skipped`] lists those skips for a set of capabilities.
//! [`conformance_tests!`] expands to one `#[tokio::test]` per behaviour.
//!
//! ```
//! use reyin_queue_conformance::{CASES, skipped};
//! use reyin_model::queue::QueueCapabilities;
//! assert_eq!(CASES.len(), 19);
//! assert!(skipped(&QueueCapabilities::all()).is_empty());
//! ```
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used)]

use bytes::Bytes;
use futures_util::{FutureExt, StreamExt};
use reyin_model::capabilities::IntRange;
use reyin_model::ids::PrinterId;
use reyin_model::media::MediaSize;
use reyin_model::queue::{
    ConfirmationToken, GroupPause, GroupState, PictureJob, PrintAdjust, PrintQueueContract,
    PrintScope, QueueCapabilities, QueueError, QueueEvent, QueueGroup, QueueItem, QueueItemId,
    QueueItemState, QueueLimit, ReleaseOutcome, ResolvedAdjust,
};
use reyin_model::units::{Dpi, Um};

/// What the fake printer does next.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Script {
    /// Print everything (and clear an earlier failure).
    Succeed,
    /// Print this many more copies, then fail (a printer problem such as media out).
    FailAfter(u32),
    /// Report these adjustment ranges from now on (`Capabilities::tear_offset` and
    /// `Capabilities::media_offset`).
    Ranges {
        /// The tear-off range.
        tear: Option<IntRange>,
        /// The media-offset range.
        offset: Option<IntRange>,
    },
}

/// One native-only operation tried by [`Harness::native_ops`] (Q19).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeProbe {
    /// The operation.
    pub op: &'static str,
    /// The capability that gates it was declared.
    pub declared: bool,
    /// The operation answered `Unsupported`.
    pub unsupported: bool,
}

/// What an owner provides to run the suite.
#[async_trait::async_trait(?Send)]
pub trait Harness {
    /// The queue under test.
    type Queue: PrintQueueContract;
    /// The queue.
    fn queue(&self) -> &Self::Queue;
    /// Two independent printers.
    fn printers(&self) -> (PrinterId, PrinterId);
    /// A small PNG the owner accepts and prints.
    fn png(&self) -> Bytes;
    /// Two different label sizes the printers take.
    fn sizes(&self) -> (MediaSize, MediaSize);
    /// Script the fake printer.
    async fn script(&mut self, printer: &PrinterId, step: Script);
    /// Drop the queue and open it again over the same storage (a crash or a reload).
    async fn restart(&mut self);
    /// Let the owner send until nothing more happens without a person.
    async fn settle(&self);
    /// Copies the printer printed so far (over restarts).
    fn printed(&self, printer: &PrinterId) -> usize;
    /// The adjustments the printer received with its last job; a field not sent is `None`.
    fn last_adjust(&self, printer: &PrinterId) -> Option<ResolvedAdjust>;
    /// Try every native-only operation (Q19). An owner without `NativeQueueOps` returns
    /// nothing.
    async fn native_ops(&mut self) -> Vec<NativeProbe> {
        Vec::new()
    }
    /// Add a picture that is kept across a restart (no secret).
    async fn add_kept_picture(&self, job: PictureJob) -> QueueItemId {
        self.queue()
            .add_picture(job.with_contains_secrets(false))
            .await
            .unwrap()
    }
    /// Change the owner's limits (a visible change, Q15). `false`: the owner has no
    /// limit setting.
    async fn change_limits(&mut self) -> bool {
        false
    }
    /// Add a picture with a secret (memory only, expiring). `None` without `secret_items`.
    async fn add_secret_picture(&mut self, printer: &PrinterId) -> Option<QueueItemId> {
        if !self.queue().capabilities().secret_items {
            return None;
        }
        let job = picture(self, printer, self.sizes().0, 1).with_contains_secrets(true);
        self.queue().add_picture(job).await.ok()
    }
    /// Let the owner's clock pass the secret expiry and run once.
    async fn advance_past_expiry(&mut self) {}
}

/// The result of one test.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Every check held.
    Passed,
    /// Not run: the owner does not declare this capability.
    Skipped(&'static str),
}

/// Every behaviour with its test name (Q14).
pub const CASES: &[(&str, &str)] = &[
    ("Q1", "q01_release_needs_confirmation"),
    ("Q2", "q02_restart_is_idle"),
    ("Q3", "q03_order_and_move"),
    ("Q4", "q04_failure_pauses_only_its_group"),
    ("Q5", "q05_roll_change_pauses_one_group"),
    ("Q6", "q06_pause_withdraws_releases"),
    ("Q7", "q07_copies_never_below_sent"),
    ("Q8", "q08_limits_change_nothing"),
    ("Q9", "q09_one_sender_per_printer"),
    ("Q10", "q10_adjust_resolved_at_release"),
    ("Q11", "q11_capabilities_declared"),
    ("Q12", "q12_no_values_in_queue_data"),
    ("Q13", "q13_clear_clear_done_remove"),
    ("Q14", "q14_suite_covers_every_behaviour"),
    ("Q15", "q15_every_change_raises_revision"),
    ("Q16", "q16_retry_keeps_sent_copies"),
    ("Q17", "q17_lagging_subscriber_resyncs"),
    ("Q18", "q18_failure_has_reason"),
    ("Q19", "q19_native_ops_gated"),
];

/// The capability each test needs, when it needs one.
const GATES: &[(&str, &str)] = &[
    ("q01_release_needs_confirmation", "pictures"),
    ("q02_restart_is_idle", "crash_recovery"),
    ("q03_order_and_move", "pictures"),
    ("q04_failure_pauses_only_its_group", "per_printer_pause"),
    ("q05_roll_change_pauses_one_group", "roll_change"),
    ("q06_pause_withdraws_releases", "pictures"),
    ("q07_copies_never_below_sent", "pictures"),
    ("q08_limits_change_nothing", "pictures"),
    ("q09_one_sender_per_printer", "pictures"),
    ("q10_adjust_resolved_at_release", "pictures"),
    ("q12_no_values_in_queue_data", "pictures"),
    ("q13_clear_clear_done_remove", "pictures"),
    ("q15_every_change_raises_revision", "pictures"),
    ("q16_retry_keeps_sent_copies", "pictures"),
    ("q17_lagging_subscriber_resyncs", "pictures"),
    ("q18_failure_has_reason", "pictures"),
];

fn declared(caps: &QueueCapabilities, name: &str) -> bool {
    !caps.missing().contains(&name)
}

/// The tests these capabilities skip, with the missing capability: `(test, capability)`.
/// Tests that need pictures and crash recovery also need `pictures`.
pub fn skipped(caps: &QueueCapabilities) -> Vec<(&'static str, &'static str)> {
    GATES
        .iter()
        .filter_map(|(t, c)| {
            if !declared(caps, c) {
                Some((*t, *c))
            } else if *c != "pictures" && !caps.pictures {
                Some((*t, "pictures"))
            } else {
                None
            }
        })
        .collect()
}

fn gate<H: Harness>(h: &H, test: &str) -> Option<Outcome> {
    skipped(&h.queue().capabilities())
        .into_iter()
        .find(|(t, _)| *t == test)
        .map(|(_, c)| Outcome::Skipped(c))
}

// ---- helpers ------------------------------------------------------------------------

/// A picture job for the harness.
pub fn picture<H: Harness + ?Sized>(
    h: &H,
    printer: &PrinterId,
    size: MediaSize,
    copies: u32,
) -> PictureJob {
    PictureJob::new(
        h.png(),
        size,
        Dpi { x: 203, y: 203 },
        copies,
        "Shelf label",
        printer.clone(),
    )
}

async fn add<H: Harness>(h: &H, printer: &PrinterId, copies: u32) -> QueueItemId {
    let size = h.sizes().0;
    h.queue()
        .add_picture(picture(h, printer, size, copies))
        .await
        .unwrap()
}

async fn token<H: Harness>(h: &H) -> ConfirmationToken {
    ConfirmationToken::new(h.queue().totals().await.unwrap().revision)
}

async fn release<H: Harness>(h: &H, scope: PrintScope) -> ReleaseOutcome {
    let t = token(h).await;
    h.queue().print_all(scope, t).await.unwrap()
}

async fn item<H: Harness>(h: &H, id: &QueueItemId) -> QueueItem {
    h.queue()
        .list()
        .await
        .unwrap()
        .into_iter()
        .find(|i| &i.id == id)
        .unwrap()
}

async fn group<H: Harness>(h: &H, p: &PrinterId) -> Option<QueueGroup> {
    h.queue()
        .groups()
        .await
        .unwrap()
        .into_iter()
        .find(|g| &g.printer == p)
}

fn sent(i: &QueueItem) -> u64 {
    i.shares.iter().map(|s| s.sent).sum()
}

// ---- the tests ----------------------------------------------------------------------

/// Q1: nothing is sent without a confirmed release; a stale token releases nothing; a
/// release is one-shot.
pub async fn q01_release_needs_confirmation<H: Harness>(h: &mut H) -> Outcome {
    if let Some(o) = gate(h, "q01_release_needs_confirmation") {
        return o;
    }
    let (p1, _) = h.printers();
    add(h, &p1, 1).await;
    h.settle().await;
    assert_eq!(h.printed(&p1), 0, "added is not sent");
    let stale = token(h).await;
    add(h, &p1, 1).await;
    assert_eq!(
        h.queue().print_all(PrintScope::All, stale).await.unwrap(),
        ReleaseOutcome::Changed
    );
    h.settle().await;
    assert_eq!(h.printed(&p1), 0, "a stale token releases nothing");
    assert_eq!(release(h, PrintScope::All).await, ReleaseOutcome::Released);
    h.settle().await;
    assert_eq!(h.printed(&p1), 2);
    let late = add(h, &p1, 1).await;
    h.settle().await;
    assert_eq!(
        h.printed(&p1),
        2,
        "an item added later waits for its own release"
    );
    assert_eq!(item(h, &late).await.state, QueueItemState::Pending);
    Outcome::Passed
}

/// Q2: after a restart the queue is idle and nothing prints.
pub async fn q02_restart_is_idle<H: Harness>(h: &mut H) -> Outcome {
    if let Some(o) = gate(h, "q02_restart_is_idle") {
        return o;
    }
    let (p1, p2) = h.printers();
    let size = h.sizes().0;
    let a = h.add_kept_picture(picture(h, &p1, size, 2)).await;
    let b = h.add_kept_picture(picture(h, &p2, size, 1)).await;
    h.restart().await;
    let l = h.queue().list().await.unwrap();
    let ids: Vec<&QueueItemId> = l.iter().map(|i| &i.id).collect();
    assert_eq!(ids, [&a, &b]);
    assert!(l.iter().all(|i| i.state == QueueItemState::Pending));
    for g in h.queue().groups().await.unwrap() {
        assert_ne!(g.state, GroupState::Running);
    }
    h.settle().await;
    assert_eq!(h.printed(&p1) + h.printed(&p2), 0);
    Outcome::Passed
}

/// Q3: order within a group; `move_item` moves only items not started and stays in the
/// group.
pub async fn q03_order_and_move<H: Harness>(h: &mut H) -> Outcome {
    if let Some(o) = gate(h, "q03_order_and_move") {
        return o;
    }
    let (p1, p2) = h.printers();
    let a = add(h, &p1, 1).await;
    let b = add(h, &p1, 1).await;
    let c = add(h, &p2, 1).await;
    h.queue().move_item(&b, Some(&a)).await.unwrap();
    assert_eq!(group(h, &p1).await.unwrap().items, [b.clone(), a.clone()]);
    assert!(matches!(
        h.queue().move_item(&a, Some(&c)).await,
        Err(QueueError::InvalidState { .. })
    ));
    h.queue().move_item(&b, None).await.unwrap();
    assert_eq!(group(h, &p1).await.unwrap().items, [a.clone(), b.clone()]);
    assert_eq!(release(h, PrintScope::All).await, ReleaseOutcome::Released);
    h.settle().await;
    assert_eq!(item(h, &a).await.state, QueueItemState::Completed);
    assert_eq!(item(h, &b).await.state, QueueItemState::Completed);
    assert!(matches!(
        h.queue().move_item(&a, None).await,
        Err(QueueError::InvalidState { .. })
    ));
    Outcome::Passed
}

/// Q4: a failure pauses only its printer's group.
pub async fn q04_failure_pauses_only_its_group<H: Harness>(h: &mut H) -> Outcome {
    if let Some(o) = gate(h, "q04_failure_pauses_only_its_group") {
        return o;
    }
    let (p1, p2) = h.printers();
    h.script(&p1, Script::FailAfter(1)).await;
    let a = add(h, &p1, 3).await;
    let b = add(h, &p2, 2).await;
    release(h, PrintScope::All).await;
    h.settle().await;
    assert_eq!(item(h, &a).await.state, QueueItemState::Failed);
    assert_eq!(
        group(h, &p1).await.unwrap().state,
        GroupState::Paused {
            pause: GroupPause::Error
        }
    );
    assert_eq!(item(h, &b).await.state, QueueItemState::Completed);
    assert_eq!(h.printed(&p2), 2);
    assert!(!matches!(
        group(h, &p2).await.unwrap().state,
        GroupState::Paused { .. }
    ));
    Outcome::Passed
}

/// Q5: another label size pauses only its group until `continue_group`; `print_all` is
/// not a roll confirmation.
pub async fn q05_roll_change_pauses_one_group<H: Harness>(h: &mut H) -> Outcome {
    if let Some(o) = gate(h, "q05_roll_change_pauses_one_group") {
        return o;
    }
    let (p1, p2) = h.printers();
    let (small, large) = h.sizes();
    h.queue().note_loaded(&p1, small).await.unwrap();
    let q = h.queue();
    q.add_picture(picture(h, &p1, small, 1)).await.unwrap();
    let second = q.add_picture(picture(h, &p1, large, 1)).await.unwrap();
    q.add_picture(picture(h, &p2, small, 1)).await.unwrap();
    release(h, PrintScope::All).await;
    h.settle().await;
    let want = GroupState::Paused {
        pause: GroupPause::RollChange {
            item: second.clone(),
            size: large,
        },
    };
    assert_eq!(group(h, &p1).await.unwrap().state, want);
    assert_eq!(h.printed(&p1), 1);
    assert_eq!(h.printed(&p2), 1, "the other group goes on");
    release(h, PrintScope::All).await;
    h.settle().await;
    assert_eq!(
        group(h, &p1).await.unwrap().state,
        want,
        "print_all confirms nothing"
    );
    let t = token(h).await;
    assert_eq!(
        h.queue().continue_group(&p1, t).await.unwrap(),
        ReleaseOutcome::Released
    );
    h.settle().await;
    assert_eq!(item(h, &second).await.state, QueueItemState::Completed);
    assert_eq!(h.printed(&p1), 2);
    Outcome::Passed
}

/// Q6: a pause withdraws every unused release; nothing is sent twice.
pub async fn q06_pause_withdraws_releases<H: Harness>(h: &mut H) -> Outcome {
    if let Some(o) = gate(h, "q06_pause_withdraws_releases") {
        return o;
    }
    let (p1, _) = h.printers();
    let a = add(h, &p1, 2).await;
    let b = add(h, &p1, 2).await;
    release(h, PrintScope::All).await;
    h.queue().pause_all().await.unwrap();
    h.settle().await;
    assert_eq!(
        group(h, &p1).await.unwrap().state,
        GroupState::Paused {
            pause: GroupPause::User
        }
    );
    assert_eq!(
        item(h, &b).await.state,
        QueueItemState::Pending,
        "withdrawn"
    );
    let before = h.printed(&p1);
    assert!(before <= 1, "only the copy already in flight may finish");
    // A new release does not lift the pause; continuing does.
    release(h, PrintScope::All).await;
    h.settle().await;
    assert_eq!(item(h, &b).await.state, QueueItemState::Pending);
    let t = token(h).await;
    h.queue().continue_group(&p1, t).await.unwrap();
    h.settle().await;
    assert_eq!(item(h, &a).await.state, QueueItemState::Completed);
    assert_eq!(item(h, &b).await.state, QueueItemState::Completed);
    assert_eq!(h.printed(&p1), 4, "every copy once");
    Outcome::Passed
}

/// Q7: copies never below those sent.
pub async fn q07_copies_never_below_sent<H: Harness>(h: &mut H) -> Outcome {
    if let Some(o) = gate(h, "q07_copies_never_below_sent") {
        return o;
    }
    let (p1, _) = h.printers();
    h.script(&p1, Script::FailAfter(2)).await;
    let a = add(h, &p1, 4).await;
    release(h, PrintScope::All).await;
    h.settle().await;
    let it = item(h, &a).await;
    assert_eq!(it.state, QueueItemState::Failed);
    let s = sent(&it);
    assert!(s >= 2, "sent {s}");
    let asked = u32::try_from(s - 1).unwrap();
    assert_eq!(
        h.queue().set_copies(&a, asked).await,
        Err(QueueError::CopiesBelowSent { asked, sent: s })
    );
    h.queue()
        .set_copies(&a, u32::try_from(s).unwrap() + 1)
        .await
        .unwrap();
    Outcome::Passed
}

/// Q8: an exceeded limit changes nothing: the revision and the list stay as they were.
pub async fn q08_limits_change_nothing<H: Harness>(h: &mut H) -> Outcome {
    if let Some(o) = gate(h, "q08_limits_change_nothing") {
        return o;
    }
    let (p1, _) = h.printers();
    let size = h.sizes().0;
    let pad = |n: usize| {
        let mut v = h.png().to_vec();
        v.resize(n, 0);
        Bytes::from(v)
    };
    // Each rejection: the limit named, and nothing changed.
    async fn refused<H: Harness>(h: &H, job: PictureJob, want: QueueLimit) {
        let rev = h.queue().totals().await.unwrap().revision;
        let before = h.queue().list().await.unwrap();
        match h.queue().add_picture(job).await {
            Err(QueueError::TooLarge { limit }) => assert_eq!(limit, want),
            other => panic!("expected TooLarge {want:?}, got {other:?}"),
        }
        assert_eq!(h.queue().totals().await.unwrap().revision, rev, "{want:?}");
        assert_eq!(h.queue().list().await.unwrap(), before, "{want:?}");
    }
    refused(h, picture(h, &p1, size, 0), QueueLimit::Copies).await;
    refused(h, picture(h, &p1, size, 100), QueueLimit::Copies).await;
    let mut big = picture(h, &p1, size, 1);
    big.png = pad((2 << 20) + 1);
    refused(h, big, QueueLimit::PictureBytes).await;
    let mut half = picture(h, &p1, size, 1);
    half.png = pad(1900 << 10);
    h.queue().add_picture(half.clone()).await.unwrap();
    refused(h, half, QueueLimit::Spool).await;
    h.queue().clear().await.unwrap();
    for _ in 0..100 {
        h.queue()
            .add_picture(picture(h, &p1, size, 1))
            .await
            .unwrap();
    }
    refused(h, picture(h, &p1, size, 1), QueueLimit::Items).await;
    assert_eq!(h.queue().list().await.unwrap().len(), 100);
    Outcome::Passed
}

/// Q9: the owner alone sends, one item at a time per printer.
pub async fn q09_one_sender_per_printer<H: Harness>(h: &mut H) -> Outcome {
    if let Some(o) = gate(h, "q09_one_sender_per_printer") {
        return o;
    }
    let (p1, _) = h.printers();
    add(h, &p1, 2).await;
    add(h, &p1, 2).await;
    release(h, PrintScope::All).await;
    let running = h
        .queue()
        .list()
        .await
        .unwrap()
        .iter()
        .filter(|i| i.state == QueueItemState::Running)
        .count();
    assert!(running <= 1, "{running} items running on one printer");
    h.settle().await;
    assert_eq!(h.printed(&p1), 4);
    Outcome::Passed
}

/// Q10: adjustments are resolved at release, against the ranges reported then.
pub async fn q10_adjust_resolved_at_release<H: Harness>(h: &mut H) -> Outcome {
    if let Some(o) = gate(h, "q10_adjust_resolved_at_release") {
        return o;
    }
    let (p1, p2) = h.printers();
    let range = |min, max| IntRange {
        min,
        max,
        default: 0,
    };
    h.script(
        &p1,
        Script::Ranges {
            tear: Some(range(0, 10_000)),
            offset: Some(range(-5000, 5000)),
        },
    )
    .await;
    h.script(
        &p2,
        Script::Ranges {
            tear: None,
            offset: None,
        },
    )
    .await;
    let adjust = PrintAdjust::new(3000, 1500, -800);
    let size = h.sizes().0;
    let q = h.queue();
    q.add_picture(picture(h, &p1, size, 1).with_adjust(adjust))
        .await
        .unwrap();
    q.add_picture(picture(h, &p2, size, 1).with_adjust(adjust))
        .await
        .unwrap();
    // The ranges change before the release: the release-time ones count.
    let (tear, offset) = (Some(range(0, 2000)), None);
    h.script(&p1, Script::Ranges { tear, offset }).await;
    release(h, PrintScope::All).await;
    h.settle().await;
    assert_eq!(h.last_adjust(&p1), Some(adjust.resolve(tear, offset)));
    let mut tear_only = ResolvedAdjust::default();
    tear_only.tear_offset = Some(Um(2000));
    assert_eq!(h.last_adjust(&p1), Some(tear_only));
    assert_eq!(
        h.last_adjust(&p2),
        Some(ResolvedAdjust::default()),
        "a printer without ranges gets no offsets"
    );
    Outcome::Passed
}

/// Q11: an operation outside the declared capabilities is `Unsupported`; a declared one
/// is not.
pub async fn q11_capabilities_declared<H: Harness>(h: &mut H) -> Outcome {
    let caps = h.queue().capabilities();
    let (p1, _) = h.printers();
    let size = h.sizes().0;
    let unsupported = |r: &Result<(), QueueError>| matches!(r, Err(QueueError::Unsupported { .. }));
    let r = h
        .queue()
        .add_picture(picture(h, &p1, size, 1))
        .await
        .map(|_| ());
    assert_eq!(unsupported(&r), !caps.pictures, "pictures");
    let r = h.queue().pause_group(&p1).await;
    assert_eq!(
        unsupported(&r),
        !caps.per_printer_pause,
        "per_printer_pause"
    );
    let r = h.queue().note_loaded(&p1, size).await;
    assert_eq!(unsupported(&r), !caps.roll_change, "roll_change");
    Outcome::Passed
}

/// Q12: queue data carries ids, counts, sizes and titles only.
pub async fn q12_no_values_in_queue_data<H: Harness>(h: &mut H) -> Outcome {
    if let Some(o) = gate(h, "q12_no_values_in_queue_data") {
        return o;
    }
    let (p1, _) = h.printers();
    let mut events = h.queue().events();
    h.script(&p1, Script::FailAfter(1)).await;
    add(h, &p1, 2).await;
    release(h, PrintScope::All).await;
    h.settle().await;
    let item_keys = [
        "id", "kind", "title", "copies", "shares", "state", "failure", "secret",
    ];
    for i in h.queue().list().await.unwrap() {
        let v = serde_json::to_value(&i).unwrap();
        for k in v.as_object().unwrap().keys() {
            assert!(item_keys.contains(&k.as_str()), "unexpected field {k}");
        }
        if let Some(f) = &i.failure {
            assert!(f.len() <= 120 && !f.contains('/') && !f.contains('\\'));
        }
    }
    let png = h.png();
    let needle = format!("{:?}", &png[8..16]);
    while let Some(Some(e)) = events.next().now_or_never() {
        let text = serde_json::to_string(&e).unwrap();
        assert!(!text.contains(&needle));
    }
    Outcome::Passed
}

/// Q13: `clear`, `clear_done` and `remove`.
pub async fn q13_clear_clear_done_remove<H: Harness>(h: &mut H) -> Outcome {
    if let Some(o) = gate(h, "q13_clear_clear_done_remove") {
        return o;
    }
    let (p1, p2) = h.printers();
    let a = add(h, &p1, 1).await;
    release(h, PrintScope::All).await;
    h.settle().await;
    assert_eq!(item(h, &a).await.state, QueueItemState::Completed);
    let b = add(h, &p1, 1).await;
    let c = add(h, &p2, 1).await;
    h.queue().clear_done().await.unwrap();
    let ids = |l: Vec<QueueItem>| l.into_iter().map(|i| i.id).collect::<Vec<_>>();
    assert_eq!(ids(h.queue().list().await.unwrap()), [b.clone(), c.clone()]);
    h.queue().remove(&b).await.unwrap();
    assert_eq!(ids(h.queue().list().await.unwrap()), [c]);
    h.queue().clear().await.unwrap();
    assert!(h.queue().list().await.unwrap().is_empty());
    assert!(matches!(
        h.queue().remove(&b).await,
        Err(QueueError::UnknownItem { .. })
    ));
    h.settle().await;
    assert_eq!(h.printed(&p1), 1);
    Outcome::Passed
}

/// Q14 ("both owners pass the same conformance tests") is a property of how the suite is
/// used, not of an owner: it holds when every owner runs [`conformance_tests!`]. This test
/// asserts nothing about the owner; it only checks that the index names one test per
/// behaviour, Q1 to Q19.
pub async fn q14_suite_covers_every_behaviour<H: Harness>(_h: &mut H) -> Outcome {
    for (n, (id, test)) in CASES.iter().enumerate() {
        assert_eq!(*id, format!("Q{}", n + 1));
        assert!(test.starts_with(&format!("q{:02}_", n + 1)));
    }
    Outcome::Passed
}

/// Q15: every visible change raises the revision and refuses older tokens: add, move,
/// copies, remove, pauses, continue, a failure, an expiry, a limit change, a reload and
/// clear.
pub async fn q15_every_change_raises_revision<H: Harness>(h: &mut H) -> Outcome {
    if let Some(o) = gate(h, "q15_every_change_raises_revision") {
        return o;
    }
    let (p1, _) = h.printers();
    let caps = h.queue().capabilities();
    // `before` is a token taken before the step; the step must raise the revision and the
    // token must be refused.
    async fn check<H: Harness>(h: &H, before: ConfirmationToken, what: &str) {
        let (p1, _) = h.printers();
        let now = token(h).await;
        assert!(
            now.revision > before.revision,
            "{what} did not raise the revision"
        );
        assert_eq!(
            h.queue().continue_group(&p1, before).await.unwrap(),
            ReleaseOutcome::Changed,
            "{what}"
        );
    }
    let t = token(h).await;
    let a = add(h, &p1, 1).await;
    check(h, t, "add").await;
    let b = add(h, &p1, 1).await;
    let t = token(h).await;
    h.queue().move_item(&b, Some(&a)).await.unwrap();
    check(h, t, "move").await;
    let t = token(h).await;
    h.queue().set_copies(&a, 2).await.unwrap();
    check(h, t, "copies").await;
    let t = token(h).await;
    h.queue().remove(&b).await.unwrap();
    check(h, t, "remove").await;
    let t = token(h).await;
    h.queue().pause_all().await.unwrap();
    check(h, t, "pause_all").await;
    if caps.per_printer_pause {
        let t = token(h).await;
        h.queue().pause_group(&p1).await.unwrap();
        check(h, t, "pause_group").await;
    }
    let t = token(h).await;
    assert_eq!(
        h.queue().continue_group(&p1, t).await.unwrap(),
        ReleaseOutcome::Released
    );
    check(h, t, "continue").await;
    h.settle().await;
    // A failure the owner finds while sending.
    h.script(&p1, Script::FailAfter(1)).await;
    add(h, &p1, 2).await;
    release(h, PrintScope::All).await;
    let t = token(h).await;
    h.settle().await;
    check(h, t, "failure").await;
    h.script(&p1, Script::Succeed).await;
    // An expiry.
    if let Some(_secret) = h.add_secret_picture(&p1).await {
        let t = token(h).await;
        h.advance_past_expiry().await;
        check(h, t, "expiry").await;
    }
    // A limit change.
    let t = token(h).await;
    if h.change_limits().await {
        check(h, t, "limits").await;
    }
    // A reload.
    if caps.crash_recovery {
        let t = token(h).await;
        h.restart().await;
        check(h, t, "reload").await;
    }
    add(h, &p1, 1).await;
    let t = token(h).await;
    h.queue().clear().await.unwrap();
    check(h, t, "clear").await;
    Outcome::Passed
}

/// Q16: `print_all` and `resume_item` retry a failed item and keep the copies sent.
/// `sent` means sent to the printer, not confirmed printed: copies in the printer's buffer
/// when it failed may never print and are not sent again, so the printed count can be
/// below the copies (never above).
pub async fn q16_retry_keeps_sent_copies<H: Harness>(h: &mut H) -> Outcome {
    if let Some(o) = gate(h, "q16_retry_keeps_sent_copies") {
        return o;
    }
    let (p1, _) = h.printers();
    h.script(&p1, Script::FailAfter(1)).await;
    let a = add(h, &p1, 3).await;
    release(h, PrintScope::All).await;
    h.settle().await;
    let it = item(h, &a).await;
    assert_eq!(it.state, QueueItemState::Failed);
    let first = sent(&it);
    assert!(first >= 1);
    h.script(&p1, Script::Succeed).await;
    assert_eq!(
        release(h, PrintScope::Printer(p1.clone())).await,
        ReleaseOutcome::Released
    );
    h.settle().await;
    let it = item(h, &a).await;
    assert_eq!(it.state, QueueItemState::Completed);
    assert_eq!(sent(&it), 3);
    assert!(h.printed(&p1) <= 3, "no copy sent twice");
    // resume_item on an item that has not failed is refused.
    assert!(matches!(
        h.queue().resume_item(&a).await,
        Err(QueueError::InvalidState { .. })
    ));
    // resume_item makes a failed item wait again, keeping its sent copies.
    h.script(&p1, Script::FailAfter(1)).await;
    let b = add(h, &p1, 3).await;
    release(h, PrintScope::All).await;
    h.settle().await;
    let failed = item(h, &b).await;
    assert_eq!(failed.state, QueueItemState::Failed);
    let kept = sent(&failed);
    h.script(&p1, Script::Succeed).await;
    h.queue().resume_item(&b).await.unwrap();
    h.settle().await;
    let waiting = item(h, &b).await;
    assert_eq!(waiting.state, QueueItemState::Pending);
    assert_eq!(sent(&waiting), kept);
    release(h, PrintScope::All).await;
    h.settle().await;
    let done = item(h, &b).await;
    assert_eq!(done.state, QueueItemState::Completed);
    assert_eq!(sent(&done), 3);
    Outcome::Passed
}

/// Q17: a lagging subscriber receives `Resync` (or every event, when the owner never lags).
pub async fn q17_lagging_subscriber_resyncs<H: Harness>(h: &mut H) -> Outcome {
    if let Some(o) = gate(h, "q17_lagging_subscriber_resyncs") {
        return o;
    }
    let (p1, _) = h.printers();
    let mut events = h.queue().events();
    let a = add(h, &p1, 1).await;
    let ops = 300;
    for n in 0..ops {
        h.queue().set_copies(&a, 1 + n % 2).await.unwrap();
    }
    let mut got = Vec::new();
    while let Some(Some(e)) = events.next().now_or_never() {
        got.push(e);
    }
    assert!(
        got.contains(&QueueEvent::Resync) || got.len() > ops as usize,
        "{} events and no resync",
        got.len()
    );
    Outcome::Passed
}

/// Q18: a failed item carries a short reason; a completed one carries none.
pub async fn q18_failure_has_reason<H: Harness>(h: &mut H) -> Outcome {
    if let Some(o) = gate(h, "q18_failure_has_reason") {
        return o;
    }
    let (p1, p2) = h.printers();
    h.script(&p1, Script::FailAfter(1)).await;
    let a = add(h, &p1, 2).await;
    let b = add(h, &p2, 1).await;
    release(h, PrintScope::All).await;
    h.settle().await;
    let fa = item(h, &a).await;
    assert_eq!(fa.state, QueueItemState::Failed);
    let reason = fa.failure.expect("a reason");
    assert!(!reason.is_empty() && reason.len() <= 120);
    assert_eq!(item(h, &b).await.failure, None);
    Outcome::Passed
}

/// Q19: native-only operations answer `Unsupported` exactly when undeclared.
pub async fn q19_native_ops_gated<H: Harness>(h: &mut H) -> Outcome {
    for p in h.native_ops().await {
        assert_eq!(p.unsupported, !p.declared, "{}", p.op);
    }
    Outcome::Passed
}

/// One `#[tokio::test]` per behaviour against the harness `$make` builds
/// (`async fn() -> impl Harness`). The calling crate needs `tokio` with `macros` and
/// `rt-multi-thread`.
#[macro_export]
macro_rules! conformance_tests {
    ($make:path) => {
        $crate::conformance_tests!(@each $make,
            q01_release_needs_confirmation, q02_restart_is_idle, q03_order_and_move,
            q04_failure_pauses_only_its_group, q05_roll_change_pauses_one_group,
            q06_pause_withdraws_releases, q07_copies_never_below_sent,
            q08_limits_change_nothing, q09_one_sender_per_printer,
            q10_adjust_resolved_at_release, q11_capabilities_declared,
            q12_no_values_in_queue_data, q13_clear_clear_done_remove,
            q14_suite_covers_every_behaviour, q15_every_change_raises_revision,
            q16_retry_keeps_sent_copies, q17_lagging_subscriber_resyncs,
            q18_failure_has_reason, q19_native_ops_gated);
    };
    (@each $make:path, $($name:ident),*) => {
        $(
            #[tokio::test(flavor = "multi_thread")]
            async fn $name() {
                let mut h = $make().await;
                if let $crate::Outcome::Skipped(cap) = $crate::$name(&mut h).await {
                    eprintln!("{} skipped: capability `{cap}` not declared", stringify!($name));
                }
            }
        )*
    };
}
