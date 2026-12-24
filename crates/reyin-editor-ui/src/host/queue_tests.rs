//! Tests of the queue of batches and packs in the host: packs queued on a real engine
//! with simulated printers, the native window of Print all and Continue, the second read after the
//! answer, the groups, and what a restart leaves. Titles come from pack files: every one is checked
//! through the real adapter.

use super::confirm::{ConfirmKind, ConfirmPort, ConfirmSummary, SpyPort, TestPort};
use super::origin::{self, ReleaseError};
use super::pack_tests::{PAPER_OUT, Rig, SLOW, pack, plain, rig_with, run};
use reyin::batch::queue::{PrintScope, QueueLimits};
use reyin::data::pack::PackStore as _;
use reyin_editor_core::screens::corpus::XSS_CORPUS;
use reyin_editor_core::screens::pack::api::PackApi;
use reyin_editor_core::screens::pack::send::{PackRunAction, SendOptions};
use reyin_editor_core::screens::queue::{
    GroupStateView, ItemStateView, PrintScopeView, QueueApi, QueueItemRef, QueueRelease,
};
use reyin_editor_core::screens::{ApiErrorKind, PageRequest, PrinterChoice};
use std::rc::Rc;
use std::time::{Duration, Instant};

/// Two printers, one pack with two roles (one label of each role per row): three rows make six
/// labels, three on each printer.
fn two_printer_rig() -> Rig {
    rig_with(
        &plain(),
        &[pack("two", "Two roles", "Label", &["a", "b"], false)],
        2,
        false,
    )
}

/// A rig with two printers and a pack of one role: an item uses the printer its role is bound to.
fn one_role_rig() -> Rig {
    rig_with(
        &plain(),
        &[pack("one", "One role", "Label", &["a"], false)],
        2,
        false,
    )
}

/// Queue the pack with its role bound to printer `index` (three labels, all on that printer).
fn queue_on(rig: &Rig, index: usize) {
    run(rig.api.bind_role(rig.pack, 0, rig.printers[index])).expect("bind");
    let s = rig.plan_without_binding();
    run(rig.api.queue_add_pack(s.plan, SendOptions::default())).expect("queue");
}

fn queue_one(rig: &Rig) {
    let s = rig.plan();
    run(rig.api.queue_add_pack(s.plan, SendOptions::default())).expect("queue");
}

fn items(rig: &Rig) -> Vec<reyin_editor_core::screens::queue::QueueItemView> {
    run(rig.api.queue_list(0, PageRequest::new(100, 100)))
        .expect("list")
        .items()
        .to_vec()
}

fn wait_until(
    rig: &Rig,
    until: impl Fn(&[reyin_editor_core::screens::queue::QueueItemView]) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let now = items(rig);
        if until(&now) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out: {now:?}");
        std::thread::sleep(Duration::from_millis(60));
    }
}

fn printed(rig: &Rig) -> Vec<usize> {
    rig.devices.iter().map(|d| d.printed().len()).collect()
}

fn answering(rig: &mut Rig) -> Rc<TestPort> {
    let port = Rc::new(TestPort::person(true));
    let dynamic: Rc<dyn ConfirmPort> = port.clone();
    rig.set_port(dynamic);
    port
}

fn declining(rig: &mut Rig) -> Rc<TestPort> {
    let port = Rc::new(TestPort::person(false));
    let dynamic: Rc<dyn ConfirmPort> = port.clone();
    rig.set_port(dynamic);
    port
}

#[test]
fn the_queue_lists_what_was_added_and_prints_nothing() {
    let rig = two_printer_rig();
    queue_one(&rig);
    let list = items(&rig);
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].state, ItemStateView::Waiting);
    assert_eq!(list[0].shares.len(), 2, "one share on each printer");
    assert_eq!(list[0].prints, 6);
    let groups = run(rig.api.queue_groups()).expect("groups");
    assert_eq!(groups.len(), 2);
    assert!(groups.iter().all(|g| g.state == GroupStateView::Running));
    assert!(
        groups
            .iter()
            .all(|g| g.entries.len() == 1 && g.entries[0].prints == 3)
    );
    let totals = run(rig.api.queue_totals()).expect("totals");
    assert_eq!((totals.items, totals.pending_prints), (1, 6));
    assert_eq!(printed(&rig), vec![0, 0], "adding prints nothing");
}

#[test]
fn declined_dialog_prints_nothing() {
    let mut rig = two_printer_rig();
    queue_one(&rig);
    let port = declining(&mut rig);
    let out = run(rig.api.queue_print_all(PrintScopeView::All, true)).expect("answered");
    assert_eq!(out, QueueRelease::Declined);
    assert_eq!(port.asked.get(), 1);
    assert_eq!(port.summaries()[0].kind(), ConfirmKind::PrintQueue);
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(printed(&rig), vec![0, 0]);
    assert_eq!(items(&rig)[0].state, ItemStateView::Waiting);
}

#[test]
fn print_all_asks_and_releases_in_order() {
    let mut rig = two_printer_rig();
    queue_one(&rig);
    queue_one(&rig);
    let port = answering(&mut rig);
    let out = run(rig.api.queue_print_all(PrintScopeView::All, true)).expect("released");
    assert_eq!(out, QueueRelease::Released);
    // One window, naming the items, the labels and the printers read by the host.
    let seen = port.summaries();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].kind(), ConfirmKind::PrintQueue);
    assert_eq!(seen[0].items, Some(2));
    assert_eq!(seen[0].labels, Some(12));
    assert_eq!(seen[0].printers, Some(2));
    wait_until(&rig, |l| l.iter().all(|i| i.state == ItemStateView::Done));
    // Both printers made every label of both items.
    assert_eq!(printed(&rig), vec![6, 6]);
}

#[test]
fn print_all_for_one_printer_releases_only_that_printer() {
    let mut rig = one_role_rig();
    queue_on(&rig, 0);
    queue_on(&rig, 1);
    let groups = run(rig.api.queue_groups()).expect("groups");
    assert_eq!(groups.len(), 2);
    let first = groups[0].printer;
    let port = answering(&mut rig);
    run(rig
        .api
        .queue_print_all(PrintScopeView::Printer(first), true))
    .expect("released");
    assert_eq!(port.summaries()[0].labels, Some(3));
    assert_eq!(port.summaries()[0].items, Some(1));
    assert_eq!(port.summaries()[0].printers, Some(1));
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline && printed(&rig).iter().sum::<usize>() < 3 {
        std::thread::sleep(Duration::from_millis(60));
    }
    std::thread::sleep(Duration::from_millis(500));
    let counts = printed(&rig);
    assert_eq!(counts.iter().sum::<usize>(), 3, "{counts:?}");
    assert!(counts.contains(&0), "the other printer waits: {counts:?}");
}

#[test]
fn a_changed_queue_after_the_dialog_is_refused_and_asked_again() {
    let mut rig = two_printer_rig();
    queue_one(&rig);
    queue_one(&rig);
    // While the window is up, the second item is taken out of the queue by something else.
    let svc = run(rig.engine.get())
        .expect("engine")
        .packs()
        .expect("packs");
    let hook = move || {
        // Another thread: the blocking service must not be called from inside the test's runtime.
        let svc = svc.clone();
        std::thread::spawn(move || {
            let list = svc.queue_list().expect("list");
            svc.queue_remove(&list[1].id).expect("removed");
        })
        .join()
        .expect("the change");
    };
    let hooked: Rc<dyn ConfirmPort> = Rc::new(SpyPort::new(true, hook));
    rig.set_port(hooked);
    let out = run(rig.api.queue_print_all(PrintScopeView::All, true)).expect("answered");
    assert_eq!(out, QueueRelease::Changed);
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(printed(&rig), vec![0, 0], "nothing printed");
    assert_eq!(items(&rig).len(), 1);
    // Asked again, the person sees the new numbers and the queue goes on.
    let port = answering(&mut rig);
    let out = run(rig.api.queue_print_all(PrintScopeView::All, true)).expect("released");
    assert_eq!(out, QueueRelease::Released);
    assert_eq!(port.summaries()[0].items, Some(1));
    wait_until(&rig, |l| l.iter().all(|i| i.state == ItemStateView::Done));
}

#[test]
fn a_move_between_the_dialog_and_the_release_changes_nothing_released() {
    let mut rig = two_printer_rig();
    queue_one(&rig);
    queue_one(&rig);
    let svc = run(rig.engine.get())
        .expect("engine")
        .packs()
        .expect("packs");
    // While the window is up, the second item is moved before the first: the same items, a
    // different order. The release compares under the queue's lock and refuses.
    let hook = move || {
        let svc = svc.clone();
        std::thread::spawn(move || {
            let list = svc.queue_list().expect("list");
            svc.queue_move(&list[1].id, Some(&list[0].id))
                .expect("moved");
        })
        .join()
        .expect("the change");
    };
    let hooked: Rc<dyn ConfirmPort> = Rc::new(SpyPort::new(true, hook));
    rig.set_port(hooked);
    let out = run(rig.api.queue_print_all(PrintScopeView::All, true)).expect("answered");
    assert_eq!(out, QueueRelease::Changed);
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(printed(&rig), vec![0, 0], "nothing was released");
    assert!(
        items(&rig)
            .iter()
            .all(|i| i.state == ItemStateView::Waiting)
    );
}

#[test]
fn a_stale_token_releases_nothing() {
    // The contract's token, not the digest, decides. Capture the revision, then add an item: the
    // token names the queue before the add, so the release is refused and nothing prints (Q1,
    // Q15).
    let rig = two_printer_rig();
    queue_one(&rig);
    let running = run(rig.engine.get()).expect("engine");
    let svc = running.packs().expect("packs");
    let before = svc.queue_revision().expect("revision");
    queue_one(&rig);
    let stale = reyin_model::queue::ConfirmationToken::new(before);
    let out = svc
        .queue_print_all_confirmed(reyin_model::queue::PrintScope::All, stale)
        .expect("asked");
    assert!(
        matches!(out, reyin_model::queue::ReleaseOutcome::Changed),
        "{out:?}"
    );
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(printed(&rig), vec![0, 0], "nothing was released");
    let list = items(&rig);
    assert_eq!(list.len(), 2, "the item added after the token still waits");
    assert!(list.iter().all(|i| i.state == ItemStateView::Waiting));
}

#[test]
fn the_dialog_lists_the_titles_and_each_printers_share() {
    let mut rig = two_printer_rig();
    queue_one(&rig);
    queue_one(&rig);
    let port = answering(&mut rig);
    run(rig.api.queue_print_all(PrintScopeView::All, true)).expect("released");
    let seen = port.summaries();
    assert_eq!(seen[0].item_titles.len(), 2);
    assert!(seen[0].item_titles.iter().all(|t| !t.as_str().is_empty()));
    assert_eq!(seen[0].printer_shares.len(), 2, "one line per printer");
    assert_eq!(
        seen[0].printer_shares.iter().map(|(_, n)| *n).sum::<u64>(),
        12
    );
    let body = seen[0].body();
    assert!(
        body.contains("Item: ") && body.contains("Printer share: "),
        "{body}"
    );
    wait_until(&rig, |l| l.iter().all(|i| i.state == ItemStateView::Done));
}

#[test]
fn an_item_added_after_a_confirmed_print_all_stays_waiting() {
    let mut rig = two_printer_rig();
    queue_one(&rig);
    let port = answering(&mut rig);
    run(rig.api.queue_print_all(PrintScopeView::All, true)).expect("released");
    wait_until(&rig, |l| l.iter().all(|i| i.state == ItemStateView::Done));
    assert_eq!(printed(&rig), vec![3, 3]);
    // "Add to queue" afterwards: its own dialog says nothing prints. The pack service's timer
    // keeps pumping; the new item must still be waiting after many ticks.
    queue_one(&rig);
    std::thread::sleep(Duration::from_millis(2_500));
    let now = items(&rig);
    assert_eq!(now.len(), 2);
    assert_eq!(now[1].state, ItemStateView::Waiting);
    assert_eq!(
        printed(&rig),
        vec![3, 3],
        "nothing printed without a new release"
    );
    assert_eq!(
        port.summaries().last().map(ConfirmSummary::kind),
        Some(ConfirmKind::QueuePack)
    );
}

#[test]
fn print_all_over_1000_prints_needs_the_checkbox_in_the_host_too() {
    let rows: Vec<(String, String, String)> = (0..1_001)
        .map(|i| (format!("N{i}"), "01000".to_owned(), "x".to_owned()))
        .collect();
    let refs: Vec<(&str, &str, &str)> = rows
        .iter()
        .map(|(a, b, c)| (a.as_str(), b.as_str(), c.as_str()))
        .collect();
    let mut rig = rig_with(
        &super::pack_tests::csv(&refs),
        &[pack("one", "One role", "Label", &["a"], false)],
        1,
        false,
    );
    queue_one(&rig);
    let port = answering(&mut rig);
    let err = run(rig.api.queue_print_all(PrintScopeView::All, false)).expect_err("needs the box");
    assert_eq!(err.kind, ApiErrorKind::Refused);
    assert_eq!(port.asked.get(), 0, "refused before any window");
    let out = run(rig.api.queue_print_all(PrintScopeView::All, true)).expect("ticked");
    assert_eq!(out, QueueRelease::Released);
}

#[test]
fn answer_for_print_all_cannot_continue_a_group_and_the_reverse() {
    let rig = two_printer_rig();
    queue_one(&rig);
    let running = run(rig.engine.get()).expect("engine");
    let svc = running.packs().expect("packs");
    let list = svc.queue_list().expect("list");
    let printer = list[0].shares[0].printer.clone();
    let other = list[0].shares[1].printer.clone();
    let all = super::confirm::Operation::new(ConfirmKind::PrintQueue, "all", 1, "d");
    let one = super::confirm::Operation::new(
        ConfirmKind::ContinueQueueGroup,
        origin::queue_scope_target(&PrintScope::Printer(printer.clone())).expect("a printer scope"),
        1,
        "d",
    );
    let port = TestPort::person(true);
    let ask = |op: &super::confirm::Operation| {
        port.ask(ConfirmSummary::new(op.clone())).expect("confirms")
    };
    // The answer for Print all does not continue a printer, and the reverse.
    assert!(matches!(
        origin::continue_queue_group(ask(&all), &one, &svc, &printer),
        Err(ReleaseError::WrongOperation(_))
    ));
    assert!(matches!(
        origin::print_queue(ask(&one), &all, &svc, PrintScope::All),
        Err(ReleaseError::WrongOperation(_))
    ));
    // A call that names another kind than the answer is refused.
    assert!(matches!(
        origin::print_queue(ask(&all), &one, &svc, PrintScope::All),
        Err(ReleaseError::WrongOperation(_))
    ));
    // The answer is for one scope: it cannot release another printer, nor every printer.
    assert!(matches!(
        origin::continue_queue_group(ask(&one), &one, &svc, &other),
        Err(ReleaseError::WrongOperation(_))
    ));
    let one_print = super::confirm::Operation::new(
        ConfirmKind::PrintQueue,
        origin::queue_scope_target(&PrintScope::Printer(printer.clone())).expect("a printer scope"),
        1,
        "d",
    );
    assert!(matches!(
        origin::print_queue(ask(&one_print), &one_print, &svc, PrintScope::All),
        Err(ReleaseError::WrongOperation(_))
    ));
    // An answer for another digest is refused too.
    let stale = super::confirm::Operation::new(ConfirmKind::PrintQueue, "all", 1, "other");
    assert!(matches!(
        origin::print_queue(ask(&all), &stale, &svc, PrintScope::All),
        Err(ReleaseError::WrongOperation(_))
    ));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        printed(&rig),
        vec![0, 0],
        "no refused call released anything"
    );
}

#[test]
fn page_supplied_item_or_printer_id_is_ignored() {
    let mut rig = two_printer_rig();
    queue_one(&rig);
    let port = answering(&mut rig);
    // Numbers the host never issued name nothing.
    let nobody = QueueItemRef::issue(9_999);
    for result in [
        run(rig.api.queue_remove(nobody)),
        run(rig.api.queue_move(nobody, None)),
    ] {
        assert_eq!(
            result.expect_err("no such item").kind,
            ApiErrorKind::NotFound
        );
    }
    assert_eq!(
        run(rig.api.queue_open(nobody)).expect_err("none").kind,
        ApiErrorKind::NotFound
    );
    let unknown = PrinterChoice::issue(9_999);
    assert_eq!(
        run(rig
            .api
            .queue_print_all(PrintScopeView::Printer(unknown), true))
        .expect_err("no such printer")
        .kind,
        ApiErrorKind::NotFound
    );
    assert_eq!(
        run(rig.api.queue_continue_group(unknown))
            .expect_err("no such printer")
            .kind,
        ApiErrorKind::NotFound
    );
    assert_eq!(
        port.asked.get(),
        0,
        "no window for a call that names nothing"
    );
    assert_eq!(items(&rig).len(), 1);
}

#[test]
fn failed_item_pauses_only_its_printer_and_continue_asks() {
    PAPER_OUT.with(|p| p.set(Some(1)));
    let mut rig = one_role_rig();
    PAPER_OUT.with(|p| p.set(None));
    queue_on(&rig, 0);
    queue_on(&rig, 1);
    let port = answering(&mut rig);
    run(rig.api.queue_print_all(PrintScopeView::All, true)).expect("released");
    // The second printer finishes its three labels; the first runs out of paper after one.
    let deadline = Instant::now() + Duration::from_secs(40);
    let held = loop {
        let groups = run(rig.api.queue_groups()).expect("groups");
        let done = printed(&rig)[1] == 3;
        if done && let Some(g) = groups.iter().find(|g| g.state.held()) {
            break g.printer;
        }
        assert!(
            Instant::now() < deadline,
            "no printer stopped: {groups:?} {:?}",
            printed(&rig)
        );
        std::thread::sleep(Duration::from_millis(80));
    };
    let groups = run(rig.api.queue_groups()).expect("groups");
    assert_eq!(
        groups.iter().filter(|g| g.state.held()).count(),
        1,
        "{groups:?}"
    );
    assert!(
        groups
            .iter()
            .any(|g| g.state == GroupStateView::Running && g.printer != held)
    );
    // Continue asks in a window, and says what it is about; a declined one changes nothing.
    let no = declining(&mut rig);
    let out = run(rig.api.queue_continue_group(held)).expect("answered");
    assert_eq!(out, QueueRelease::Declined);
    assert_eq!(no.summaries()[0].kind(), ConfirmKind::ContinueQueueGroup);
    assert_eq!(no.summaries()[0].printers, Some(1));
    let groups = run(rig.api.queue_groups()).expect("groups");
    assert!(groups.iter().any(|g| g.state.held()), "still held");
    let _ = port;
}

#[test]
fn after_a_restart_items_are_listed_and_nothing_prints() {
    SLOW.with(|s| s.set(Some(1)));
    let rig = two_printer_rig();
    SLOW.with(|s| s.set(None));
    queue_one(&rig);
    // The engine goes away as at the end of a session; the journal keeps the queue.
    rig.engine.shutdown();
    let list = items(&rig);
    assert_eq!(
        list.len(),
        1,
        "the queue is read again when the engine is built"
    );
    assert!(
        matches!(
            list[0].state,
            ItemStateView::Waiting | ItemStateView::Paused
        ),
        "{:?}",
        list[0].state
    );
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(printed(&rig), vec![0, 0], "a restart is never a resume");
    assert_eq!(
        rig.engine.pinned(),
        1,
        "a queue with items keeps the engine up"
    );
}

/// Print the one queued pack until the first printer runs out of paper after one label.
fn print_until_paper_out(rig: &mut Rig) -> Rc<TestPort> {
    let port = answering(rig);
    run(rig.api.queue_print_all(PrintScopeView::All, true)).expect("released");
    wait_until(rig, |l| l[0].state == ItemStateView::Paused);
    port
}

/// Stop the engine and damage the files of the one run, so that the next start cannot load it.
fn restart_with_a_damaged_run(rig: &Rig) {
    rig.engine.shutdown();
    let spool = rig.dir.path().join("data").join("spool");
    let run_dir = std::fs::read_dir(spool)
        .expect("spool")
        .map(|entry| entry.expect("entry").path())
        .find(|path| path.join("template.json").exists())
        .expect("the run's files");
    std::fs::write(run_dir.join("template.json"), b"damaged").expect("damage");
}

/// The totals leave out what Print all does not send, in every call that gives them.
#[test]
fn a_paused_run_is_not_counted_as_waiting() {
    PAPER_OUT.with(|p| p.set(Some(1)));
    let mut rig = one_role_rig();
    PAPER_OUT.with(|p| p.set(None));
    queue_on(&rig, 0);
    print_until_paper_out(&mut rig);
    let totals = run(rig.api.queue_totals()).expect("totals");
    assert_eq!((totals.items, totals.pending_prints), (1, 0));
    let view = run(rig.api.queue_view(PageRequest::new(100, 100))).expect("view");
    assert_eq!(view.totals, totals);
}

/// A pack goes out whole, so it also waits on a free printer while another of its printers is
/// held. The free printer names the item to remove too.
#[test]
fn a_printer_that_waits_for_a_held_one_says_how_to_free_it() {
    PAPER_OUT.with(|p| p.set(Some(1)));
    let mut rig = two_printer_rig();
    PAPER_OUT.with(|p| p.set(None));
    queue_one(&rig);
    print_until_paper_out(&mut rig);
    let deadline = Instant::now() + Duration::from_secs(30);
    while printed(&rig)[1] < 3 {
        assert!(Instant::now() < deadline, "the second printer finishes");
        std::thread::sleep(Duration::from_millis(50));
    }
    // The run's status is read once more before the engine goes away.
    items(&rig);
    restart_with_a_damaged_run(&rig);
    let states = |rig: &Rig| -> Vec<GroupStateView> {
        let groups = run(rig.api.queue_groups()).expect("groups");
        groups.into_iter().map(|g| g.state).collect()
    };
    let held = GroupStateView::HeldByItem { item_number: 1 };
    assert_eq!(states(&rig), std::slice::from_ref(&held));
    queue_one(&rig);
    assert_eq!(states(&rig), [held.clone(), held]);
    let stranded = items(&rig)[0].item;
    run(rig.api.queue_remove(stranded)).expect("remove");
    assert_eq!(
        states(&rig),
        [GroupStateView::Running, GroupStateView::Running]
    );
}

/// A part cut off mid-print whose run cannot be read again: its printer says what it waits for
/// and how to free it, Print all has nothing to send, and Remove frees the printer.
#[test]
fn a_part_that_holds_its_printer_says_how_to_free_it() {
    PAPER_OUT.with(|p| p.set(Some(1)));
    let mut rig = one_role_rig();
    PAPER_OUT.with(|p| p.set(None));
    queue_on(&rig, 0);
    let port = print_until_paper_out(&mut rig);
    restart_with_a_damaged_run(&rig);

    let list = items(&rig);
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].state, ItemStateView::NotResumable);
    let groups = run(rig.api.queue_groups()).expect("groups");
    let why = groups[0].state.sentence().expect("the printer says why");
    assert!(why.contains("Remove item 1 to free the printer"), "{why}");
    assert!(why.contains("print as soon as it is free"), "{why}");
    assert!(!groups[0].state.can_continue());
    let asked = port.asked.get();
    let refused = run(rig.api.queue_print_all(PrintScopeView::All, true)).expect_err("nothing");
    assert_eq!(refused.code, Some("nothing_to_print"));
    assert_eq!(port.asked.get(), asked, "no window for nothing");
    run(rig.api.queue_remove(list[0].item)).expect("remove");
    assert!(items(&rig).is_empty());
    assert_eq!(printed(&rig)[0], 1, "only what was out before the restart");
}

#[test]
fn move_remove_clear_pause_work_and_are_listed_unconfirmed() {
    let mut rig = two_printer_rig();
    for _ in 0..3 {
        queue_one(&rig);
    }
    let port = answering(&mut rig);
    let before = items(&rig);
    assert_eq!(before.len(), 3);
    // Move the last item to the front.
    run(rig.api.queue_move(before[2].item, Some(before[0].item))).expect("move");
    let after = items(&rig);
    assert_eq!(after[0].item, before[2].item);
    assert_eq!(
        after.iter().map(|i| i.number).collect::<Vec<_>>(),
        vec![1, 2, 3]
    );
    // Remove one, then pause (every printer is held), then clear.
    run(rig.api.queue_remove(after[1].item)).expect("remove");
    assert_eq!(items(&rig).len(), 2);
    run(rig.api.queue_pause()).expect("pause");
    let groups = run(rig.api.queue_groups()).expect("groups");
    assert!(groups.iter().all(|g| g.state == GroupStateView::ByPerson));
    run(rig.api.queue_clear()).expect("clear");
    assert!(items(&rig).is_empty());
    assert_eq!(run(rig.api.queue_len()).expect("len"), 0);
    // Not one of them asked a window, and nothing printed.
    assert_eq!(port.asked.get(), 0);
    assert_eq!(printed(&rig), vec![0, 0]);
    assert_eq!(rig.engine.pinned(), 0, "an empty queue lets the engine go");
}

#[test]
fn queue_limit_reached_says_which() {
    let rig = two_printer_rig();
    queue_one(&rig);
    let running = run(rig.engine.get()).expect("engine");
    running
        .packs()
        .expect("packs")
        .queue_set_limits(QueueLimits::new(1, 200_000, 1 << 30))
        .expect("limits");
    let s = rig.plan();
    let error = run(rig.api.queue_add_pack(s.plan, SendOptions::default())).expect_err("full");
    assert_eq!(error.kind, ApiErrorKind::Limit);
    assert_eq!(error.code, Some("queue_items"));
    let limit = reyin_editor_core::screens::queue::QueueLimitHit::of_code("queue_items");
    assert!(limit.is_some());
    // The prints limit names itself.
    running
        .packs()
        .expect("packs")
        .queue_set_limits(QueueLimits::new(500, 6, 1 << 30))
        .expect("limits");
    let s = rig.plan();
    let error = run(rig.api.queue_add_pack(s.plan, SendOptions::default())).expect_err("full");
    assert_eq!(error.code, Some("queue_prints"));
}

#[test]
fn a_pack_item_opens_its_run_and_a_second_open_names_the_same_run() {
    let rig = two_printer_rig();
    queue_one(&rig);
    let item = items(&rig)[0].item;
    let first = run(rig.api.queue_open(item)).expect("open");
    let second = run(rig.api.queue_open(item)).expect("open again");
    assert_eq!(first, second);
    let view = run(rig.api.pack_run_status(first)).expect("the run of the item");
    assert_eq!(view.total, 6);
    assert!(!view.phase.ended(), "{view:?}");
    assert!(view.actions().contains(&PackRunAction::Cancel));
}

#[test]
fn hostile_pack_title_through_the_real_adapter_is_inert() {
    let mut tried = 0;
    for (i, text) in XSS_CORPUS.iter().enumerate() {
        let name = format!("{text} {i}");
        let p = pack("two", &name, text, &["a", "b"], false);
        if reyin::data::pack::MemoryPackStore::new().save(&p).is_err() {
            continue;
        }
        tried += 1;
        let mut rig = rig_with(&plain(), &[p], 2, false);
        queue_one(&rig);
        let list = items(&rig);
        let groups = run(rig.api.queue_groups()).expect("groups");
        let clean = |t: &str| {
            !t.chars().any(|c| {
                c.is_control()
                    || ('\u{202A}'..='\u{202E}').contains(&c)
                    || c == '\u{2066}'
                    || c == '\u{200B}'
                    || c == '\u{FEFF}'
            })
        };
        assert!(clean(list[0].title.as_str()), "{:?}", list[0].title);
        assert!(
            list[0]
                .shares
                .iter()
                .all(|s| clean(s.printer_name.as_str()))
        );
        assert!(
            groups.iter().all(
                |g| clean(g.name.as_str()) && g.entries.iter().all(|e| clean(e.title.as_str()))
            )
        );
        // The window lists the titles and the printers' shares: hostile text is inert there too.
        let port = answering(&mut rig);
        run(rig.api.queue_print_all(PrintScopeView::All, true)).expect("released");
        let seen = port.summaries();
        assert!(seen[0].item_titles.iter().all(|t| clean(t.as_str())));
        assert!(
            seen[0]
                .printer_shares
                .iter()
                .all(|(n, _)| clean(n.as_str()))
        );
        let body = seen[0].body();
        assert!(body.lines().all(clean), "{body:?}");
    }
    assert!(
        tried >= 5,
        "{tried} hostile packs were accepted by the validator"
    );
}

#[test]
fn engine_lock_state_reaches_the_drawer() {
    let rig = two_printer_rig();
    queue_one(&rig);
    // Another program holds the data folder: the drawer says so, with the code of the other steps.
    rig.engine.shutdown();
    let make = reyin::Manager::builder().data_dir(rig.dir.path().join("data"));
    let other = reyin::blocking::Manager::from_builder(make).expect("the other program");
    let error = run(rig.api.queue_list(0, PageRequest::new(100, 100))).expect_err("locked");
    assert_eq!(error.kind, ApiErrorKind::Busy);
    assert_eq!(
        error.code,
        Some(reyin_editor_core::screens::batch::preview_step::CODE_DATA_DIR_LOCKED)
    );
    other.shutdown().expect("shutdown");
}

/// One walk from a hostile pack file and a hostile data file to a restart, on the
/// simulator with the test port: pick, check, Add to queue (a window), the drawer, Print all (a
/// window), the run, a printer that runs out of paper, Continue (a window) and a restart. Every
/// text the page would draw on the way is clean, every window is asked once with the kind of its
/// call, and nothing prints before its answer.
#[test]
fn one_walk_with_a_hostile_pack_and_a_hostile_data_file_from_pick_to_restart() {
    let clean = |t: &str| {
        !t.chars().any(|c| {
            c.is_control()
                || ('\u{202A}'..='\u{202E}').contains(&c)
                || ('\u{2066}'..='\u{2069}').contains(&c)
                || c == '\u{200B}'
                || c == '\u{FEFF}'
        })
    };
    // The characters the data policy marks invalid: the shared strict predicate of `reyin-data`,
    // less tab, line feed and carriage return (a file cell may carry those in some fields).
    let policy_rejects =
        |c: char| reyin::data::is_hidden_char(c) && !matches!(c, '\t' | '\n' | '\r');
    let mut walked = 0;
    let mut refused = 0;
    let mut blocked = 0;
    let mut engine_refused = 0;
    for (i, text) in XSS_CORPUS.iter().enumerate() {
        let mut p = pack("hostile", &format!("{text} {i}"), text, &["a"], false);
        p.description = Some((*text).to_owned());
        // A pack file the validator refuses never reaches a screen: it is counted, not skipped quietly.
        if reyin::data::pack::MemoryPackStore::new().save(&p).is_err() {
            refused += 1;
            continue;
        }
        // The data file holds the string too; the first printer runs out of paper after a label.
        let data = super::pack_tests::csv(&[(text, "01000", "x"), ("Bo", "02000", "y")]);
        PAPER_OUT.with(|c| c.set(Some(1)));
        let mut rig = rig_with(&data, &[p], 2, false);
        PAPER_OUT.with(|c| c.set(None));
        // Pick and check: the page gets clean text only.
        let s = {
            run(rig.api.bind_role(rig.pack, 0, rig.printers[0])).expect("bind");
            rig.plan_without_binding()
        };
        assert!(clean(s.pack_name.as_str()));
        let groups =
            run(rig.api.pack_groups(s.plan, 0, PageRequest::plan_rows(20))).expect("groups");
        for g in groups.items() {
            let entries = run(rig
                .api
                .pack_entries(s.plan, g.group, 0, PageRequest::plan_rows(20)))
            .expect("entries");
            for e in entries.items() {
                assert!(clean(e.member.as_str()));
                assert!(
                    e.texts
                        .iter()
                        .all(|t| clean(t.name.as_str()) && clean(t.value.as_str()))
                );
            }
        }
        // Add to queue asks first; nothing prints.
        let port = answering(&mut rig);
        // A plan with a blocking finding (the cell is not usable for a key of the pack) cannot be
        // queued: the refusal is the proof, and the string is counted, not skipped quietly.
        if !s.blocking.is_empty() {
            let error = run(rig.api.queue_add_pack(s.plan, SendOptions::default()))
                .expect_err("a blocked plan is refused");
            assert_eq!(error.code, Some("blocked"), "string #{i}: {error:?}");
            assert_eq!(port.summaries().len(), 0, "no window for a blocked plan");
            blocked += 1;
            continue;
        }
        walked += 1;
        // A hostile cell the pack cannot take leaves an invalid entry: the person accepts that, and
        // the window says so (the refusal without it is tested in `pack_tests`).
        let options = SendOptions {
            accept_invalid: s.invalid > 0,
            ..SendOptions::default()
        };
        // The engine may still refuse the document of one hostile string (the same `blocked`): then
        // nothing is queued or printed, and the string is counted as refused by the engine.
        match run(rig.api.queue_add_pack(s.plan, options)) {
            Ok(_) => {}
            Err(error) => {
                assert_eq!(error.code, Some("blocked"), "string #{i}: {error:?}");
                assert_eq!(printed(&rig), vec![0, 0], "string #{i}");
                assert!(items(&rig).is_empty(), "string #{i}");
                // Each refusal is explained: the string holds a character the data policy rejects.
                assert!(
                    text.chars().any(policy_rejects),
                    "string #{i} was refused by the engine for no known reason"
                );
                walked -= 1;
                engine_refused += 1;
                continue;
            }
        }
        assert_eq!(port.summaries().len(), 1, "one window for Add to queue");
        assert_eq!(printed(&rig), vec![0, 0]);
        // The drawer lists it, with clean text, and prints nothing.
        let listed = items(&rig);
        assert_eq!(listed.len(), 1);
        assert!(clean(listed[0].title.as_str()));
        assert!(
            listed[0]
                .shares
                .iter()
                .all(|s| clean(s.printer_name.as_str()))
        );
        // Print all asks (a second window) and releases.
        run(rig.api.queue_print_all(PrintScopeView::All, true)).expect("released");
        let kinds = port.summaries();
        assert_eq!(kinds.len(), 2, "one window for Print all");
        assert_eq!(kinds[1].kind(), ConfirmKind::PrintQueue);
        // The printer without paper holds; its group says so, and Continue asks.
        let deadline = Instant::now() + Duration::from_secs(40);
        let held = loop {
            let groups = run(rig.api.queue_groups()).expect("groups");
            if let Some(g) = groups.iter().find(|g| g.state.held()) {
                assert!(clean(g.name.as_str()));
                break g.printer;
            }
            assert!(Instant::now() < deadline, "no printer stopped: {groups:?}");
            std::thread::sleep(Duration::from_millis(80));
        };
        let no = declining(&mut rig);
        assert_eq!(
            run(rig.api.queue_continue_group(held)).expect("answered"),
            QueueRelease::Declined
        );
        assert_eq!(no.summaries()[0].kind(), ConfirmKind::ContinueQueueGroup);
        // A confirmed Continue asks once more and releases the printer.
        let yes = answering(&mut rig);
        assert_eq!(
            run(rig.api.queue_continue_group(held)).expect("answered"),
            QueueRelease::Released
        );
        assert_eq!(yes.summaries().len(), 1);
        // A restart lists the item and prints nothing by itself.
        let before = printed(&rig);
        rig.engine.shutdown();
        assert_eq!(items(&rig).len(), 1);
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(printed(&rig), before, "a restart is never a resume");
    }
    // Every string of the corpus is walked or refused by the pack validator (no bound on the walk).
    assert_eq!(
        walked + refused + blocked + engine_refused,
        XSS_CORPUS.len()
    );
    eprintln!(
        "walked {walked}, refused by the validator {refused}, blocked plans {blocked}, refused by the engine {engine_refused}"
    );
    assert!(walked >= 3, "only {walked} hostile packs were accepted");
    // The six invisible-character strings (#25, #26, #51 to #54) give a plan with no label, which the
    // engine refuses. A different count means the corpus or the engine changed: look before updating.
    assert_eq!(engine_refused, 6, "the engine-refused count changed");
}

/// The desktop queue refuses a Bluetooth choice before it stores anything: the
/// queue engine registers no Bluetooth provider (no permission prompt from the
/// background service), so the item would be kept and never sent. USB, network
/// and simulator choices keep their path.
#[test]
fn the_queue_refuses_a_bluetooth_printer() {
    use crate::printer_picker::FIELD;
    let choice =
        |kind: &str| format!("b|dev{FIELD}{kind}{FIELD}addr-{kind}{FIELD}generic-tspl-203");
    assert!(super::queue::queue_refuses_bluetooth(&choice("ble")));
    assert!(super::queue::queue_refuses_bluetooth(&choice("bt-classic")));
    for allowed in ["usb", "tcp", "sim"] {
        assert!(
            !super::queue::queue_refuses_bluetooth(&choice(allowed)),
            "{allowed} must stay accepted"
        );
    }
    // A legacy plain choice keeps the device id, whose prefix is the link kind.
    assert!(super::queue::queue_refuses_bluetooth("b|ble:ble:legacy"));
    assert!(super::queue::queue_refuses_bluetooth("n|bt:AA:BB:CC"));
    // A plain USB choice is not Bluetooth; the queue refuses it later as unknown.
    assert!(!super::queue::queue_refuses_bluetooth("b|usb-a"));
    assert!(!super::queue::queue_refuses_bluetooth("b|dev"));
}
