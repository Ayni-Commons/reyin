//! The print queue contract's conformance suite (Q1 to Q19), run against [`WebQueue`], the
//! web (wasm) owner of the queue (decision D2, packet P4).
//!
//! The harness is a scripted fake printer per printer id ([`Script`]): the queue resolves each
//! copy's adjustments against the fake's ranges at release (Q10), and the harness sends one
//! copy at a time through [`WebQueue::next_copy`], exactly as the browser branch does. This
//! owner declares every capability the suite gates on, including `crash_recovery` (Q2: the list
//! survives a reload and comes back idle), so every test runs and no skip is hidden (Q14).
//! `no_conformance_test_skips_on_both_owners` fails if a skip appears on either owner.
#![allow(clippy::unwrap_used, clippy::expect_used, missing_docs)]

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use bytes::Bytes;
use reyin_editor_core::queue::{PrinterRanges, WebQueue, WebStep};
use reyin_model::capabilities::IntRange;
use reyin_model::ids::PrinterId;
use reyin_model::media::MediaSize;
use reyin_model::queue::{
    GroupPause, GroupState, PrintQueueContract, QueueCapabilities, QueueItem, QueueItemState,
    QueueRevision, QueueTotals, ReleaseOutcome, ResolvedAdjust,
};
use reyin_model::units::Um;
use reyin_queue_conformance::{Harness, Script, conformance_tests, skipped};

/// The fake printer's state, by printer id.
#[derive(Debug, Default)]
struct FakePrinter {
    /// Adjustment ranges reported now (tear, media offset).
    ranges: (Option<IntRange>, Option<IntRange>),
    /// Copies that still succeed before the next failure; `None`: no failure.
    left_ok: Option<usize>,
    /// Copies the fake printed.
    printed: usize,
    /// The adjustments of the last job it received.
    last: Option<ResolvedAdjust>,
}

/// Two fake printers.
#[derive(Debug, Default)]
struct Rig {
    printers: RefCell<BTreeMap<String, FakePrinter>>,
}

impl Rig {
    fn with(&self, printer: &PrinterId, f: impl FnOnce(&mut FakePrinter)) {
        f(self
            .printers
            .borrow_mut()
            .entry(printer.0.clone())
            .or_default());
    }

    fn get(&self) -> std::cell::Ref<'_, BTreeMap<String, FakePrinter>> {
        self.printers.borrow()
    }
}

impl PrinterRanges for Rig {
    fn ranges(&self, printer: &PrinterId) -> (Option<IntRange>, Option<IntRange>) {
        self.printers
            .borrow()
            .get(&printer.0)
            .map_or((None, None), |p| p.ranges)
    }
}

/// The harness: the queue, its fake printers and the two printer ids.
struct WebHarness {
    rig: Rc<Rig>,
    queue: WebQueue,
    p1: PrinterId,
    p2: PrinterId,
}

impl WebHarness {
    fn new() -> Self {
        let rig = Rc::new(Rig::default());
        let p1 = PrinterId("usb:conf-one".to_string());
        let p2 = PrinterId("http://127.0.0.1:8632".to_string());
        let queue = WebQueue::with_ranges(rig.clone());
        Self { rig, queue, p1, p2 }
    }
}

#[async_trait::async_trait(?Send)]
impl Harness for WebHarness {
    type Queue = WebQueue;

    fn queue(&self) -> &WebQueue {
        &self.queue
    }

    fn printers(&self) -> (PrinterId, PrinterId) {
        (self.p1.clone(), self.p2.clone())
    }

    fn png(&self) -> Bytes {
        Bytes::from_static(
            b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x00\x00\x00\x01\x00\x00\x00\x01\
              \x08\x06\x00\x00\x00\x1f\x15\xc4\x89\x00\x00\x00\nIDATx\x9cc\x00\x01\
              \x00\x00\x05\x00\x01\r\n-\xb4\x00\x00\x00\x00IEND\xaeB`\x82",
        )
    }

    fn sizes(&self) -> (MediaSize, MediaSize) {
        (
            MediaSize {
                width: Um::from_mm(50),
                length: Some(Um::from_mm(30)),
            },
            MediaSize {
                width: Um::from_mm(40),
                length: Some(Um::from_mm(20)),
            },
        )
    }

    async fn script(&mut self, printer: &PrinterId, step: Script) {
        match step {
            Script::Succeed => self.rig.with(printer, |p| p.left_ok = None),
            Script::FailAfter(prints) => self
                .rig
                .with(printer, |p| p.left_ok = Some(prints as usize)),
            Script::Ranges { tear, offset } => {
                self.rig.with(printer, |p| p.ranges = (tear, offset))
            }
            _ => unreachable!("no other script steps"),
        }
    }

    async fn restart(&mut self) {
        let text = self.queue.to_json();
        self.queue = WebQueue::with_ranges(self.rig.clone());
        self.queue
            .restore(&text)
            .expect("the stored web queue reads back");
    }

    async fn settle(&self) {
        while let WebStep::Send(copy) = self.queue.next_copy() {
            let outcome = {
                let mut printers = self.rig.printers.borrow_mut();
                let printer = printers.entry(copy.printer.0.clone()).or_default();
                printer.last = Some(copy.adjust);
                match printer.left_ok {
                    Some(0) => Err("the printer ran out of paper".to_string()),
                    Some(left) => {
                        printer.left_ok = Some(left.saturating_sub(1));
                        printer.printed += 1;
                        Ok(())
                    }
                    None => {
                        printer.printed += 1;
                        Ok(())
                    }
                }
            };
            match outcome {
                Ok(()) => self.queue.copy_sent(&copy.item, &copy.printer),
                Err(reason) => self.queue.copy_failed(&copy.item, &copy.printer, &reason),
            }
        }
    }

    fn printed(&self, printer: &PrinterId) -> usize {
        self.rig.get().get(&printer.0).map_or(0, |p| p.printed)
    }

    fn last_adjust(&self, printer: &PrinterId) -> Option<ResolvedAdjust> {
        self.rig.get().get(&printer.0).and_then(|p| p.last)
    }
}

async fn web() -> WebHarness {
    WebHarness::new()
}

conformance_tests!(web);

/// Both owners declare every capability the suite gates on, so neither skips a test.
///
/// The desktop owner (`reyin_batch::queue::QueueService`) also checks this against itself in
/// `crates/reyin-batch/tests/conformance.rs` (`no_conformance_test_is_skipped`). The web owner
/// now declares `crash_recovery` (Q2: the list survives a reload and comes back idle), so this
/// list is empty and a new skip fails here before it can hide a behaviour.
#[tokio::test(flavor = "multi_thread")]
async fn no_conformance_test_skips_on_both_owners() {
    let harness = web().await;
    let caps = harness.queue().capabilities();
    let web_skips = skipped(&caps);
    for (test, capability) in &web_skips {
        eprintln!("web owner skips {test}: capability `{capability}` not declared");
    }
    assert!(
        web_skips.is_empty(),
        "the web owner must run every test; it skipped {web_skips:?}"
    );
    // What the desktop owner declares (`QueueService::capabilities`): everything the suite
    // gates on, without native confirmation windows (no test is gated on that).
    let desktop = QueueCapabilities::all().with_confirm_native(false);
    let desktop_skips = skipped(&desktop);
    assert!(
        desktop_skips.is_empty(),
        "the desktop owner no longer runs every test: {desktop_skips:?}"
    );
    // Not vacuous in the other direction: this owner does run every test.
    assert_eq!(web_skips.len(), 0);
}

/// Q11: the declared capabilities are exactly the ones the browser build can honour.
#[tokio::test(flavor = "multi_thread")]
async fn declared_capabilities_are_the_web_build_ones() {
    let harness = web().await;
    let caps = harness.queue().capabilities();
    assert!(caps.pictures && caps.per_printer_pause && caps.roll_change && caps.crash_recovery);
    assert!(!caps.labels && !caps.packs && !caps.batches);
    assert!(!caps.secret_items && !caps.counters);
    assert!(
        !caps.confirm_native,
        "the browser confirm is not a native window"
    );
}

/// Q1 and Q15 together: a stale token releases nothing, and a plain release arms only.
#[tokio::test(flavor = "multi_thread")]
async fn a_release_only_arms_and_a_stale_token_changes_nothing() {
    let harness = web().await;
    let (p1, _) = harness.printers();
    let size = harness.sizes().0;
    PrintQueueContract::add_picture(
        harness.queue(),
        reyin_queue_conformance::picture(&harness, &p1, size, 2),
    )
    .await
    .unwrap();
    let stale = reyin_model::queue::ConfirmationToken::new(QueueRevision(0));
    assert_eq!(
        PrintQueueContract::print_all(harness.queue(), reyin_model::queue::PrintScope::All, stale)
            .await
            .unwrap(),
        ReleaseOutcome::Changed
    );
    assert_eq!(harness.printed(&p1), 0, "nothing was sent");
    let current = reyin_model::queue::ConfirmationToken::new(
        PrintQueueContract::totals(harness.queue())
            .await
            .unwrap()
            .revision,
    );
    assert_eq!(
        PrintQueueContract::print_all(
            harness.queue(),
            reyin_model::queue::PrintScope::All,
            current
        )
        .await
        .unwrap(),
        ReleaseOutcome::Released
    );
    // Armed, not sent: the harness (the one sender) still has to drive it.
    assert_eq!(harness.printed(&p1), 0);
    harness.settle().await;
    assert_eq!(harness.printed(&p1), 2);
}

/// Q4/Q5/Q16: a failure pauses only its group, and a release retries the failed item.
#[tokio::test(flavor = "multi_thread")]
async fn a_group_failure_does_not_stop_another_printer() {
    let mut harness = web().await;
    let (p1, p2) = harness.printers();
    harness.script(&p1, Script::FailAfter(1)).await;
    let size = harness.sizes().0;
    for (printer, copies) in [(p1.clone(), 2), (p2.clone(), 2)] {
        PrintQueueContract::add_picture(
            harness.queue(),
            reyin_queue_conformance::picture(&harness, &printer, size, copies),
        )
        .await
        .unwrap();
    }
    let token = reyin_model::queue::ConfirmationToken::new(
        PrintQueueContract::totals(harness.queue())
            .await
            .unwrap()
            .revision,
    );
    PrintQueueContract::print_all(harness.queue(), reyin_model::queue::PrintScope::All, token)
        .await
        .unwrap();
    harness.settle().await;
    assert_eq!(harness.printed(&p2), 2, "the other printer went on");
    assert_eq!(
        PrintQueueContract::groups(harness.queue()).await.unwrap()[0].state,
        GroupState::Paused {
            pause: GroupPause::Error
        }
    );
    let items: Vec<QueueItem> = PrintQueueContract::list(harness.queue()).await.unwrap();
    assert!(items.iter().any(|i| i.state == QueueItemState::Failed));
    // A release retries the failed item, keeping the copy already sent (Q16).
    harness.script(&p1, Script::Succeed).await;
    let token = reyin_model::queue::ConfirmationToken::new(
        PrintQueueContract::totals(harness.queue())
            .await
            .unwrap()
            .revision,
    );
    PrintQueueContract::print_all(harness.queue(), reyin_model::queue::PrintScope::All, token)
        .await
        .unwrap();
    harness.settle().await;
    let items: Vec<QueueItem> = PrintQueueContract::list(harness.queue()).await.unwrap();
    let retried = items.iter().find(|i| i.id.0.contains("q1")).unwrap();
    assert_eq!(retried.state, QueueItemState::Completed);
    assert_eq!(
        retried.shares.iter().map(|s| s.sent).sum::<u64>(),
        2,
        "every copy sent once"
    );
    assert!(harness.printed(&p1) <= 2);
}

/// Q1/Q15: a release only covers what was shown; nothing joins it later.
#[tokio::test(flavor = "multi_thread")]
async fn an_item_added_after_a_release_waits() {
    let harness = web().await;
    let (p1, _) = harness.printers();
    let size = harness.sizes().0;
    let first = PrintQueueContract::add_picture(
        harness.queue(),
        reyin_queue_conformance::picture(&harness, &p1, size, 1),
    )
    .await
    .unwrap();
    let token = reyin_model::queue::ConfirmationToken::new(
        PrintQueueContract::totals(harness.queue())
            .await
            .unwrap()
            .revision,
    );
    let later = PrintQueueContract::add_picture(
        harness.queue(),
        reyin_queue_conformance::picture(&harness, &p1, size, 1),
    )
    .await
    .unwrap();
    assert_eq!(
        PrintQueueContract::print_all(harness.queue(), reyin_model::queue::PrintScope::All, token)
            .await
            .unwrap(),
        ReleaseOutcome::Changed,
        "the queue changed after the token"
    );
    harness.settle().await;
    assert_eq!(harness.printed(&p1), 0);
    let token = reyin_model::queue::ConfirmationToken::new(
        PrintQueueContract::totals(harness.queue())
            .await
            .unwrap()
            .revision,
    );
    PrintQueueContract::print_all(harness.queue(), reyin_model::queue::PrintScope::All, token)
        .await
        .unwrap();
    harness.settle().await;
    assert_eq!(harness.printed(&p1), 2);
    let items: Vec<QueueItem> = PrintQueueContract::list(harness.queue()).await.unwrap();
    assert!(items.iter().all(|i| i.state == QueueItemState::Completed));
    assert_eq!(
        items.iter().map(|i| &i.id).collect::<Vec<_>>(),
        [&first, &later]
    );
}

/// The totals a person is shown agree with the items and the revision.
#[tokio::test(flavor = "multi_thread")]
async fn totals_agree_with_the_list() {
    let harness = web().await;
    let (p1, _) = harness.printers();
    let size = harness.sizes().0;
    for copies in [1, 3] {
        PrintQueueContract::add_picture(
            harness.queue(),
            reyin_queue_conformance::picture(&harness, &p1, size, copies),
        )
        .await
        .unwrap();
    }
    let totals: QueueTotals = PrintQueueContract::totals(harness.queue()).await.unwrap();
    assert_eq!(totals.items, 2);
    assert_eq!(totals.pending_prints, 4);
    assert_eq!(totals.sent_prints, 0);
    assert_eq!(totals.revision, harness.queue().revision());
}
