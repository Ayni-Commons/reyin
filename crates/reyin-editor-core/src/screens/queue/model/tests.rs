use super::*;
use crate::screens::corpus::XSS_CORPUS;
use crate::screens::queue::fakes::{FakeQueueApi, group_of};
use crate::screens::queue::{CONFIRMED_QUEUE_CALLS, QueueApi, UNCONFIRMED_QUEUE_CALLS};
use crate::screens::text::display_text;
use std::future::Future;

fn ready<F: Future>(f: F) -> F::Output {
    let waker = std::task::Waker::noop();
    let mut cx = std::task::Context::from_waker(waker);
    let mut f = std::pin::pin!(f);
    match f.as_mut().poll(&mut cx) {
        std::task::Poll::Ready(v) => v,
        std::task::Poll::Pending => panic!("a fake never waits"),
    }
}

fn view_of(fake: &FakeQueueApi) -> QueueView {
    let page = ready(fake.queue_list(0, PageRequestExt::page())).expect("a fake answers");
    QueueView {
        items: page.items().to_vec(),
        more: page.next.is_some(),
        groups: ready(fake.queue_groups()).expect("a fake answers"),
        totals: ready(fake.queue_totals()).expect("a fake answers"),
    }
}

struct PageRequestExt;
impl PageRequestExt {
    fn page() -> crate::screens::PageRequest {
        crate::screens::PageRequest::new(QUEUE_PAGE, QUEUE_PAGE)
    }
}

fn set_state(fake: &FakeQueueApi, state: ItemStateView) {
    for i in fake.items.borrow_mut().iter_mut() {
        i.state = state;
        for s in &mut i.shares {
            s.state = state;
        }
    }
}

#[test]
fn queue_view_for_each_drawer_state() {
    // Empty.
    let empty = view_of(&FakeQueueApi::empty());
    assert_eq!(DrawerState::of(&empty), DrawerState::Empty);
    // Waiting.
    let fake = FakeQueueApi::new();
    assert_eq!(DrawerState::of(&view_of(&fake)), DrawerState::Waiting);
    // Running: one item prints.
    fake.items.borrow_mut()[0].state = ItemStateView::Printing;
    assert_eq!(DrawerState::of(&view_of(&fake)), DrawerState::Running);
    // Group failed: the other printers go on.
    fake.groups.borrow_mut()[0].state = GroupStateView::AfterFailure;
    assert_eq!(DrawerState::of(&view_of(&fake)), DrawerState::Failed);
    // Roll change.
    fake.groups.borrow_mut()[0].state = GroupStateView::MediaChange {
        item_number: 3,
        size: display_text("100 x 150 mm", 40),
    };
    assert_eq!(DrawerState::of(&view_of(&fake)), DrawerState::RollChange);
    // After a restart: items paused, no group held.
    let fake = FakeQueueApi::new();
    set_state(&fake, ItemStateView::Paused);
    assert_eq!(DrawerState::of(&view_of(&fake)), DrawerState::AfterRestart);
    assert!(
        DrawerState::AfterRestart
            .sentence()
            .contains("Nothing prints by itself")
    );
    // Paused by the person.
    let fake = FakeQueueApi::new();
    fake.groups.borrow_mut()[1].state = GroupStateView::ByPerson;
    assert_eq!(DrawerState::of(&view_of(&fake)), DrawerState::Paused);
    // All ended.
    let fake = FakeQueueApi::new();
    set_state(&fake, ItemStateView::Done);
    assert_eq!(DrawerState::of(&view_of(&fake)), DrawerState::AllDone);
    // Limit reached.
    let mut full = view_of(&FakeQueueApi::new());
    full.totals.items = 500;
    assert_eq!(
        DrawerState::of(&full),
        DrawerState::Full(QueueLimitHit::Items)
    );
    full.totals = QueueTotals {
        items: 3,
        pending_prints: 200_000,
        movable: 3,
        done: 0,
    };
    assert_eq!(
        DrawerState::of(&full),
        DrawerState::Full(QueueLimitHit::Prints)
    );
    // Every state has its own sentence.
    let mut sentences: Vec<&str> = [
        DrawerState::Empty,
        DrawerState::Waiting,
        DrawerState::Running,
        DrawerState::Failed,
        DrawerState::RollChange,
        DrawerState::AfterRestart,
        DrawerState::Paused,
        DrawerState::AllDone,
        DrawerState::Full(QueueLimitHit::Items),
    ]
    .iter()
    .map(|s| s.sentence())
    .collect();
    sentences.sort_unstable();
    sentences.dedup();
    assert_eq!(sentences.len(), 9);
}

#[test]
fn group_pause_sentences_are_fixed_and_unknown_is_generic() {
    let hostile = display_text(XSS_CORPUS[0], 40);
    let states = [
        GroupStateView::ByPerson,
        GroupStateView::AfterFailure,
        GroupStateView::MediaChange {
            item_number: 2,
            size: hostile.clone(),
        },
        GroupStateView::NeedsKey { item_number: 4 },
        GroupStateView::HeldByItem { item_number: 5 },
        GroupStateView::Other,
    ];
    assert_eq!(GroupStateView::Running.sentence(), None);
    for state in &states {
        let sentence = state.sentence().expect("a held printer says why");
        assert!(state.held());
        // Only the item's number and the size come from outside.
        if !matches!(state, GroupStateView::MediaChange { .. }) {
            assert!(!sentence.contains(hostile.as_str()));
        }
    }
    assert_eq!(
        GroupStateView::AfterFailure.sentence().as_deref(),
        Some("Printer stopped after a failed label; continue when it is fixed.")
    );
    assert!(
        GroupStateView::Other
            .sentence()
            .expect("generic")
            .contains("held")
    );
    // A group that waits for a key goes on only when the key comes; an unknown one cannot be
    // continued from here.
    assert!(!GroupStateView::NeedsKey { item_number: 1 }.can_continue());
    assert!(!GroupStateView::Other.can_continue());
    // Continue would not move an item that cannot be resumed; the sentence names what does.
    let held = GroupStateView::HeldByItem { item_number: 5 };
    assert!(!held.can_continue());
    assert!(
        held.sentence()
            .expect("says why")
            .ends_with("Remove item 5 to free the printer.")
    );
    assert!(GroupStateView::AfterFailure.can_continue());
}

#[test]
fn media_hold_names_the_item_and_the_size() {
    let state = GroupStateView::MediaChange {
        item_number: 3,
        size: display_text("100 x 150 mm", 40),
    };
    assert_eq!(
        state.sentence().as_deref(),
        Some("Load the roll for item 3 (100 x 150 mm), then Continue.")
    );
    assert!(state.can_continue());
}

#[test]
fn print_all_over_1000_prints_needs_the_checkbox() {
    let mut view = view_of(&FakeQueueApi::new());
    let gate = drawer_gate(false, false);
    assert_eq!(pending_in_scope(&view, PrintScopeView::All), 147);
    assert_eq!(
        can_print_all(&view, PrintScopeView::All, gate, false),
        Ok(())
    );
    view.totals.pending_prints = 1_000;
    assert_eq!(
        can_print_all(&view, PrintScopeView::All, gate, false),
        Ok(())
    );
    view.totals.pending_prints = 1_001;
    assert_eq!(
        can_print_all(&view, PrintScopeView::All, gate, false),
        Err(PrintBlock::LargeNotChecked)
    );
    assert_eq!(
        can_print_all(&view, PrintScopeView::All, gate, true),
        Ok(())
    );
    // The scope of one printer counts that printer's prints only.
    let printer = PrinterChoice::issue(1);
    assert_eq!(
        pending_in_scope(&view, PrintScopeView::Printer(printer)),
        17
    );
    assert_eq!(
        can_print_all(&view, PrintScopeView::Printer(printer), gate, false),
        Ok(())
    );
    // Nothing waits for an unknown printer.
    assert_eq!(
        can_print_all(
            &view,
            PrintScopeView::Printer(PrinterChoice::issue(9)),
            gate,
            true
        ),
        Err(PrintBlock::Nothing)
    );
}

#[test]
fn drawer_gate_blocks_the_other_list_while_one_prints() {
    assert_eq!(
        drawer_gate(false, false),
        DrawerGate {
            labels_blocked: false,
            packs_blocked: false
        }
    );
    // The labels print: the packs' Print all is off.
    let gate = drawer_gate(true, false);
    assert!(gate.packs_blocked && !gate.labels_blocked);
    // The packs print: the labels' Print all is off.
    let gate = drawer_gate(false, true);
    assert!(gate.labels_blocked && !gate.packs_blocked);
    assert_eq!(gate.sentence(), Some(OTHER_LIST_PRINTING_SENTENCE));
    assert_eq!(drawer_gate(false, false).sentence(), None);
    // The gate holds in the Print all rule too.
    let view = view_of(&FakeQueueApi::new());
    assert_eq!(
        can_print_all(&view, PrintScopeView::All, drawer_gate(true, false), true),
        Err(PrintBlock::OtherList)
    );
}

#[test]
fn queue_page_never_exceeds_100() {
    let fake = FakeQueueApi::empty();
    {
        let mut items = fake.items.borrow_mut();
        let template = FakeQueueApi::new().items.borrow()[0].clone();
        for n in 0..500u32 {
            let mut item = template.clone();
            item.item = QueueItemRef::issue(u64::from(n) + 1);
            item.number = n + 1;
            items.push(item);
        }
    }
    let ask = crate::screens::PageRequest::new(10_000, QUEUE_PAGE);
    let page = ready(fake.queue_list(0, ask)).expect("a fake answers");
    assert_eq!(page.items().len(), 100);
    assert!(page.next.is_some());
    assert_eq!(page.total, Some(500));
    let last = ready(fake.queue_list(400, ask)).expect("a fake answers");
    assert_eq!(last.items().len(), 100);
    assert!(last.next.is_none());
}

#[test]
fn copies_change_only_for_a_label_or_picture_that_has_not_started() {
    // A run's copies belong to its plan.
    for item in view_of(&FakeQueueApi::new()).items {
        assert!(!item.copies_editable(), "{:?}", item.kind);
    }
    let mut item = view_of(&FakeQueueApi::new()).items.remove(0);
    item.kind = QueueKindView::Label;
    item.state = ItemStateView::Waiting;
    assert!(item.copies_editable());
    // A secret label's request is kept only for its job: the engine refuses copies changes.
    item.secret_present = true;
    assert!(!item.copies_editable());
    item.secret_present = false;
    item.state = ItemStateView::Printing;
    assert!(!item.copies_editable(), "a label already printing is fixed");
    item.state = ItemStateView::Done;
    assert!(!item.copies_editable());
    // A picture that failed keeps its sent copies and can be given more before a retry.
    let mut picture = item.clone();
    picture.kind = QueueKindView::Picture;
    picture.state = ItemStateView::Failed;
    assert!(picture.copies_editable());
    picture.state = ItemStateView::Paused;
    assert!(!picture.copies_editable());
    assert!(COPIES_FIXED_SENTENCE.contains("batch or a pack"));
}

#[test]
fn a_failed_item_carries_its_reason_and_the_group_its_state() {
    let fake = FakeQueueApi::new();
    fake.items.borrow_mut()[0].failure = Some(display_text("paper out", 200));
    fake.items.borrow_mut()[0].state = ItemStateView::Failed;
    let view = view_of(&fake);
    assert_eq!(
        view.items[0].failure().map(|r| r.as_str()),
        Some("paper out")
    );
    assert_eq!(view.items[0].state, ItemStateView::Failed);
    assert_eq!(GroupStateView::Running.word(), "Ready");
    assert_eq!(GroupStateView::Running.slug(), "ready");
    assert_eq!(GroupStateView::AfterFailure.word(), "Stopped");
    assert_eq!(GroupStateView::AfterFailure.slug(), "stopped");
    assert_eq!(GroupStateView::ByPerson.word(), "Paused");
    assert_eq!(
        GroupStateView::MediaChange {
            item_number: 1,
            size: display_text("100 x 150 mm", 40)
        }
        .word(),
        "Change the roll"
    );
}

#[test]
fn try_again_is_offered_only_for_a_failed_picture() {
    // A failed picture waits again without sending anything; a failed run would resume a paused
    // run and send, so the list never offers it (the run panel and Continue do).
    let mut entry = group_of(
        0,
        "A",
        &view_of(&FakeQueueApi::new()).items,
        GroupStateView::Running,
    )
    .entries
    .remove(0);
    entry.kind = QueueKindView::Picture;
    entry.state = ItemStateView::Failed;
    assert!(entry.retryable());
    entry.state = ItemStateView::Waiting;
    assert!(!entry.retryable());
    entry.state = ItemStateView::Failed;
    entry.kind = QueueKindView::Pack;
    assert!(!entry.retryable(), "a run resumes only with a release");
    assert!(entry.can_open(), "its own panel is the way to retry it");
    entry.kind = QueueKindView::Label;
    assert!(!entry.retryable());
}

#[test]
fn a_move_in_one_printers_group_names_only_that_printers_neighbours() {
    let fake = FakeQueueApi::new();
    let items = view_of(&fake).items;
    let printer_a = group_of(0, "A", &items, GroupStateView::Running);
    // A has items 1 and 2; B has 1 and 3.
    assert_eq!(
        move_target_in_group(&printer_a.entries, 1, MoveWay::Earlier),
        Some(Some(items[0].item))
    );
    assert_eq!(
        move_target_in_group(&printer_a.entries, 0, MoveWay::Earlier),
        None
    );
    assert_eq!(
        move_target_in_group(&printer_a.entries, 0, MoveWay::Later),
        Some(None),
        "later than the last entry: the end of its printer's group"
    );
    // A started entry never moves, and nothing moves before it.
    let mut started = printer_a.entries.clone();
    started[0].state = ItemStateView::Printing;
    assert_eq!(move_target_in_group(&started, 0, MoveWay::Later), None);
    assert_eq!(move_target_in_group(&started, 1, MoveWay::Earlier), None);
}

#[test]
fn limit_slugs_have_sentences() {
    for limit in QueueLimitHit::ALL {
        assert_eq!(QueueLimitHit::of_code(limit.code()), Some(limit));
        assert!(limit.sentence().len() > 20);
    }
    assert_eq!(QueueLimitHit::of_code("queue_other"), None);
    let sentences: Vec<&str> = QueueLimitHit::ALL.iter().map(|l| l.sentence()).collect();
    assert!(sentences[0].contains("500"));
    assert!(sentences[1].contains("200,000"));
    assert!(sentences[2].contains("1 GiB"));
}

#[test]
fn secret_item_says_memory_only_and_removable_only() {
    let mut item = view_of(&FakeQueueApi::new()).items.remove(0);
    assert_eq!(item.note(), None);
    item.secret_present = true;
    assert_eq!(item.note(), Some(MEMORY_ONLY_SENTENCE));
    assert!(MEMORY_ONLY_SENTENCE.contains("memory only"));
    assert!(MEMORY_ONLY_SENTENCE.contains("cannot be resumed after a restart"));
    item.state = ItemStateView::NotResumable;
    assert_eq!(item.note(), Some(REMOVE_ONLY_SENTENCE));
    item.kept_by_clear = true;
    assert_eq!(item.note(), Some(MAY_RECOVER_SENTENCE));
    // The waiting part of a batch says why Clear leaves it, and nothing once it prints.
    let mut part = view_of(&FakeQueueApi::new()).items.remove(0);
    part.kept_by_clear = true;
    assert_eq!(part.note(), Some(BATCH_PART_SENTENCE));
    part.state = ItemStateView::Printing;
    assert_eq!(part.note(), None);
    assert!(!item.movable());
    assert!(item.removable());
    assert!(!item.can_open() || item.kind == QueueKindView::Pack);
    // An item that waits for a key cannot be opened until the key comes.
    item.state = ItemStateView::NeedsKey;
    assert!(!item.can_open());
}

#[test]
fn poll_delay_by_state() {
    use std::time::Duration;
    assert_eq!(next_poll_delay(DrawerState::Empty), None);
    assert_eq!(
        next_poll_delay(DrawerState::Running),
        Some(Duration::from_secs(1))
    );
    for slow in [
        DrawerState::Waiting,
        DrawerState::Failed,
        DrawerState::RollChange,
        DrawerState::AfterRestart,
        DrawerState::Paused,
        DrawerState::AllDone,
    ] {
        assert_eq!(next_poll_delay(slow), Some(Duration::from_secs(5)));
    }
}

#[test]
fn moves_name_the_neighbour_and_never_jump_a_started_item() {
    let fake = FakeQueueApi::new();
    let items = view_of(&fake).items;
    assert_eq!(move_target(&items, 0, MoveWay::Earlier), None);
    assert_eq!(
        move_target(&items, 1, MoveWay::Earlier),
        Some(Some(items[0].item))
    );
    assert_eq!(
        move_target(&items, 0, MoveWay::Later),
        Some(Some(items[2].item))
    );
    // The last item moves nowhere later; the one before it goes to the end.
    assert_eq!(move_target(&items, 2, MoveWay::Later), None);
    assert_eq!(move_target(&items, 1, MoveWay::Later), Some(None));
    // An item that started does not move, and nothing moves before it.
    let mut started = items.clone();
    started[0].state = ItemStateView::Printing;
    assert_eq!(move_target(&started, 0, MoveWay::Later), None);
    assert_eq!(move_target(&started, 1, MoveWay::Earlier), None);
    // The fake applies the move like the engine: the order changes, the numbers follow.
    ready(fake.queue_move(items[2].item, Some(items[0].item))).expect("a fake answers");
    let after: Vec<u64> = view_of(&fake).items.iter().map(|i| i.item.id()).collect();
    assert_eq!(after, vec![3, 1, 2]);
}

#[test]
fn group_pending_prints_leave_out_ended_entries() {
    let fake = FakeQueueApi::new();
    let mut items = view_of(&fake).items;
    items[1].shares[0].state = ItemStateView::Done;
    let group = group_of(0, "A", &items, GroupStateView::Running);
    assert_eq!(group.pending_prints(), 30);
}

/// Print all sends neither a run that stopped nor a part whose run is gone, so neither counts as
/// waiting: with nothing else in the queue the button says so instead of asking for nothing.
#[test]
fn what_print_all_does_not_send_is_not_counted_as_waiting() {
    let mut view = view_of(&FakeQueueApi::new());
    for state in [ItemStateView::Paused, ItemStateView::NotResumable] {
        for group in &mut view.groups {
            for entry in &mut group.entries {
                entry.state = state;
                assert_eq!(entry.release_prints(true), 0, "{state:?}");
            }
            assert_eq!(group.pending_prints(), 0);
        }
    }
}

#[test]
fn the_calls_are_listed_as_confirmed_or_not() {
    let source = include_str!("../api.rs");
    let code = source.split("#[async_trait").nth(1).expect("the trait");
    let mut methods: Vec<&str> = code
        .lines()
        .filter_map(|l| l.trim().strip_prefix("async fn "))
        .filter_map(|l| l.split(['(', '<']).next())
        .collect();
    methods.sort_unstable();
    let reads = [
        "queue_len",
        "queue_list",
        "queue_view",
        "queue_groups",
        "queue_totals",
        "queue_open",
        "queue_sending",
    ];
    let mut listed: Vec<&str> = CONFIRMED_QUEUE_CALLS
        .iter()
        .copied()
        .chain(UNCONFIRMED_QUEUE_CALLS.iter().map(|(n, _)| *n))
        .chain(reads)
        .collect();
    listed.sort_unstable();
    assert_eq!(
        methods, listed,
        "every call is confirmed, unconfirmed or a read"
    );
    for (_, what) in UNCONFIRMED_QUEUE_CALLS {
        assert!(!what.is_empty());
    }
}

#[test]
fn hostile_titles_stay_display_text() {
    for index in 0..XSS_CORPUS.len() {
        let view = view_of(&FakeQueueApi::hostile(index));
        for item in &view.items {
            assert!(!item.title.as_str().chars().any(char::is_control));
        }
    }
}
