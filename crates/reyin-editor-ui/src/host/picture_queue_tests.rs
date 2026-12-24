//! Tests of the Print screen's labels in the core queue (D2 P3): "Add to queue" as a picture item
//! on a real engine with simulated printers, through the same window, release and restart rules
//! as packs (`queue_tests.rs`).

use super::confirm::{ConfirmKind, ConfirmPort, SpyPort, TestPort};
use super::pack_tests::{Rig, pack, plain, rig_with, run};
use reyin_editor_core::screens::queue::{
    GroupStateView, ItemStateView, PictureRequest, PrintScopeView, QueueApi, QueueItemRef,
    QueueItemView, QueueKindView, QueueRelease,
};
use reyin_editor_core::screens::{ApiErrorKind, BatchApi, PageRequest};
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

fn rig() -> Rig {
    rig_with(
        &plain(),
        &[pack("one", "One role", "Label", &["a"], false)],
        2,
        false,
    )
}

/// The Print screen's choice for the rig's printer `index`, with its address and profile.
fn choice(rig: &Rig, index: usize) -> String {
    let running = run(rig.engine.get()).expect("engine");
    let mut all = running.manager().printers().expect("printers");
    // The simulated printers share a name: tell them apart by id.
    all.sort_by(|a, b| a.id.0.cmp(&b.id.0));
    assert_eq!(all.len(), rig.names.len());
    let info = &all[index];
    let f = crate::printer_picker::FIELD;
    let kind = serde_json::to_string(&info.address.kind).expect("kind");
    format!(
        "{}{f}{}{f}{}{f}{}",
        info.id.0,
        kind.trim_matches('"'),
        info.address.address,
        info.profile_id
    )
}

fn png() -> Vec<u8> {
    png_of(40_000)
}

/// The picture of a label of `width_um`, rendered as the Print screen renders it. Two widths give
/// two different pictures, so a test can tell which one a file holds.
fn png_of(width_um: i32) -> Vec<u8> {
    crate::preview_png(
        &reyin_editor_core::Editor::new(crate::test_label_document(width_um, 30_000))
            .resolve(&reyin_editor_core::DataRecord::new())
            .expect("resolve"),
    )
    .expect("render")
}

fn request(rig: &Rig, index: usize, copies: u32, secret: bool) -> PictureRequest {
    request_png(rig, index, copies, secret, png())
}

fn request_png(rig: &Rig, index: usize, copies: u32, secret: bool, png: Vec<u8>) -> PictureRequest {
    PictureRequest {
        png,
        width_um: 40_000,
        length_um: 30_000,
        dpi: 203,
        copies,
        title: "Shelf label".into(),
        printer: choice(rig, index),
        adjust: reyin_model::queue::PrintAdjust::default(),
        secret_present: secret,
    }
}

fn add(rig: &Rig, index: usize, copies: u32, secret: bool) -> QueueItemRef {
    add_png(rig, index, copies, secret, png())
}

fn add_png(rig: &Rig, index: usize, copies: u32, secret: bool, png: Vec<u8>) -> QueueItemRef {
    run(rig
        .api
        .queue_add_picture(request_png(rig, index, copies, secret, png)))
    .expect("added")
}

fn items(rig: &Rig) -> Vec<QueueItemView> {
    run(rig.api.queue_list(0, PageRequest::new(100, 100)))
        .expect("list")
        .items()
        .to_vec()
}

fn printed(rig: &Rig) -> Vec<usize> {
    rig.devices.iter().map(|d| d.printed().len()).collect()
}

fn port(rig: &mut Rig, yes: bool) -> Rc<TestPort> {
    let port = Rc::new(TestPort::person(yes));
    let dynamic: Rc<dyn ConfirmPort> = port.clone();
    rig.set_port(dynamic);
    port
}

fn wait_printed(rig: &Rig, want: &[usize]) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while printed(rig) != want {
        assert!(
            Instant::now() < deadline,
            "{:?} != {want:?}: {:?}",
            printed(rig),
            items(rig)
        );
        std::thread::sleep(Duration::from_millis(60));
    }
}

fn store_files(rig: &Rig) -> usize {
    let dir = rig
        .dir
        .path()
        .join("data")
        .join(super::engine::PICTURE_STORE_DIR);
    std::fs::read_dir(dir).map_or(0, |d| d.filter_map(Result::ok).count())
}

/// The data folder of the rig (the engine's data directory: its journal, picture store and spool).
fn data_dir(rig: &Rig) -> std::path::PathBuf {
    rig.dir.path().join("data")
}

/// Whether any file under `dir` (or its subfolders) holds `needle`.
fn holds_bytes(dir: &Path, needle: &[u8]) -> bool {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .any(|e| {
            let p = e.path();
            if p.is_dir() {
                holds_bytes(&p, needle)
            } else {
                std::fs::read(&p).is_ok_and(|b| b.windows(needle.len()).any(|w| w == needle))
            }
        })
}

#[test]
fn an_added_picture_is_listed_and_prints_nothing() {
    let rig = rig();
    add(&rig, 0, 2, false);
    let list = items(&rig);
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].kind, QueueKindView::Picture);
    assert_eq!(list[0].kind.word(), "Label");
    assert_eq!(list[0].title.as_str(), "Shelf label");
    assert_eq!(list[0].prints, 2);
    assert_eq!(list[0].state, ItemStateView::Waiting);
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(printed(&rig), vec![0, 0], "adding prints nothing");
}

#[test]
fn a_declined_dialog_prints_no_picture() {
    let mut rig = rig();
    add(&rig, 0, 1, false);
    let no = port(&mut rig, false);
    let out = run(rig.api.queue_print_all(PrintScopeView::All, true)).expect("answered");
    assert_eq!(out, QueueRelease::Declined);
    assert_eq!(no.summaries()[0].kind(), ConfirmKind::PrintQueue);
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(printed(&rig), vec![0, 0]);
}

#[test]
fn print_all_asks_once_and_prints_the_pictures_in_order() {
    let mut rig = rig();
    add(&rig, 0, 2, false);
    add(&rig, 0, 1, true);
    let yes = port(&mut rig, true);
    let out = run(rig.api.queue_print_all(PrintScopeView::All, true)).expect("released");
    assert_eq!(out, QueueRelease::Released);
    assert_eq!(yes.asked.get(), 1);
    let seen = &yes.summaries()[0];
    assert_eq!(seen.items, Some(2));
    assert_eq!(seen.labels, Some(3));
    wait_printed(&rig, &[3, 0]);
}

#[test]
fn print_all_for_one_printer_leaves_the_other() {
    let mut rig = rig();
    add(&rig, 0, 1, false);
    add(&rig, 1, 1, false);
    let _yes = port(&mut rig, true);
    let first = run(rig.api.queue_groups()).expect("groups")[0].printer;
    let out = run(rig
        .api
        .queue_print_all(PrintScopeView::Printer(first), true))
    .expect("ok");
    assert_eq!(out, QueueRelease::Released);
    let deadline = Instant::now() + Duration::from_secs(30);
    while printed(&rig).iter().sum::<usize>() < 1 {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(60));
    }
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(printed(&rig).iter().sum::<usize>(), 1, "one printer only");
}

#[test]
fn a_queue_that_changed_after_the_dialog_releases_nothing() {
    let mut rig = rig();
    add(&rig, 0, 1, false);
    add(&rig, 0, 1, false);
    // While the window is up, the second picture is taken out by something else.
    let svc = run(rig.engine.get())
        .expect("engine")
        .packs()
        .expect("packs");
    let hook = move || {
        let svc = svc.clone();
        std::thread::spawn(move || {
            let list = svc.queue_list().expect("list");
            svc.queue_remove(&list[1].id).expect("removed");
        })
        .join()
        .expect("the change");
    };
    let hooked: Rc<dyn ConfirmPort> = Rc::new(super::confirm::SpyPort::new(true, hook));
    rig.set_port(hooked);
    let out = run(rig.api.queue_print_all(PrintScopeView::All, true)).expect("answered");
    assert_eq!(out, QueueRelease::Changed);
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(printed(&rig), vec![0, 0], "nothing released");
    assert_eq!(items(&rig).len(), 1);
}

#[test]
fn after_a_restart_a_stored_picture_is_listed_a_secret_one_is_gone_and_nothing_prints() {
    let rig = rig();
    add(&rig, 0, 1, false);
    add(&rig, 0, 1, true);
    assert_eq!(items(&rig).len(), 2);
    assert!(store_files(&rig) >= 1, "the plain picture is stored");
    rig.engine.shutdown();
    let list = items(&rig);
    assert_eq!(
        list.len(),
        1,
        "the secret picture lived in memory only: {list:?}"
    );
    assert_eq!(list[0].kind, QueueKindView::Picture);
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(printed(&rig), vec![0, 0], "a restart is never a resume");
}

#[test]
fn the_first_count_after_a_restart_finds_the_stored_items_and_prints_nothing() {
    let rig = rig();
    add(&rig, 0, 1, false);
    rig.engine.shutdown();
    // The toolbar's count alone, before anything else opened the queue.
    assert_eq!(run(rig.api.queue_len()).expect("len"), 1);
    assert!(
        rig.engine.pinned() >= 1,
        "a queue with items keeps the engine"
    );
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(printed(&rig), vec![0, 0], "counting is never a resume");
}

#[test]
fn counting_an_empty_queue_after_a_start_lets_the_engine_go() {
    let rig = rig();
    rig.engine.shutdown();
    assert!(rig.engine.has_journal());
    let uses = rig.engine.uses();
    assert_eq!(run(rig.api.queue_len()).expect("len"), 0);
    assert!(!rig.engine.is_running(), "the data folder is free again");
    // Looked at once: the timer's next counts do not build it again.
    assert_eq!(run(rig.api.queue_len()).expect("len"), 0);
    assert_eq!(rig.engine.uses(), uses + 1);
}

#[test]
fn a_secret_label_is_not_on_disk_before_or_after_it_prints() {
    let mut rig = rig();
    let secret = png_of(41_000);
    let plain = png_of(51_000);
    // The secret picture and a plain one: the plain one is stored, so the same walk proves it
    // can see a picture that really is on disk.
    add_png(&rig, 0, 2, true, secret.clone());
    add_png(&rig, 0, 1, false, plain.clone());
    let data = data_dir(&rig);
    let spool = data.join("spool");
    assert!(holds_bytes(&data, &plain), "the plain picture is stored");
    assert!(!holds_bytes(&data, &secret), "the secret picture is not");
    assert!(!holds_bytes(&spool, &secret), "nor in the spool");
    let _yes = port(&mut rig, true);
    run(rig.api.queue_print_all(PrintScopeView::All, true)).expect("released");
    // After the release, while the jobs are still printing: neither the data folder (its journal
    // and picture store) nor the spool may hold the secret picture.
    assert!(
        !holds_bytes(&data, &secret),
        "the secret picture reached the data folder after the release"
    );
    assert!(
        !holds_bytes(&spool, &secret),
        "the secret picture reached the spool after the release"
    );
    wait_printed(&rig, &[3, 0]);
    assert!(
        !holds_bytes(&data, &secret),
        "the secret picture is on disk after it printed"
    );
    assert!(
        !holds_bytes(&spool, &secret),
        "the secret picture stayed in the spool"
    );
}

#[test]
fn move_remove_clear_and_pause_on_pictures_ask_nothing() {
    let mut rig = rig();
    for _ in 0..3 {
        add(&rig, 0, 1, false);
    }
    let yes = port(&mut rig, true);
    let before = items(&rig);
    run(rig.api.queue_move(before[2].item, Some(before[0].item))).expect("move");
    assert_eq!(items(&rig)[0].item, before[2].item);
    run(rig.api.queue_remove(before[1].item)).expect("remove");
    assert_eq!(items(&rig).len(), 2);
    run(rig.api.queue_pause()).expect("pause");
    let groups = run(rig.api.queue_groups()).expect("groups");
    assert!(groups.iter().all(|g| g.state == GroupStateView::ByPerson));
    run(rig.api.queue_clear()).expect("clear");
    assert!(items(&rig).is_empty());
    assert_eq!(yes.asked.get(), 0);
    assert_eq!(printed(&rig), vec![0, 0]);
}

#[test]
fn picture_limits_are_refused_with_their_code() {
    let rig = rig();
    let mut r = request(&rig, 0, 1, false);
    r.copies = 0;
    let e = run(rig.api.queue_add_picture(r)).expect_err("no copies");
    assert_eq!(e.kind, ApiErrorKind::Refused);
    let mut r = request(&rig, 0, 1, false);
    r.copies = u32::MAX;
    let e = run(rig.api.queue_add_picture(r)).expect_err("too many");
    assert_eq!(e.kind, ApiErrorKind::Limit);
    assert_eq!(e.code, Some("queue_copies"));
    let mut r = request(&rig, 0, 1, false);
    r.png = b"not a png".to_vec();
    assert!(run(rig.api.queue_add_picture(r)).is_err());
    assert!(items(&rig).is_empty());
}

#[test]
fn a_made_up_printer_or_item_is_refused() {
    let rig = rig();
    let mut r = request(&rig, 0, 1, false);
    r.printer = "made-up".into();
    let e = run(rig.api.queue_add_picture(r)).expect_err("no printer");
    assert_eq!(e.code, Some("printer_unknown"));
    add(&rig, 0, 1, false);
    let e = run(rig.api.queue_remove(QueueItemRef::issue(9_999))).expect_err("made up");
    assert_eq!(e.kind, ApiErrorKind::NotFound);
    assert_eq!(items(&rig).len(), 1);
}

#[test]
fn a_printer_without_a_profile_asks_to_be_set_up() {
    let rig = rig();
    let f = crate::printer_picker::FIELD;
    let mut r = request(&rig, 0, 1, false);
    // The picker writes no profile for a printer that still needs setup.
    r.printer = format!("n|usb-a{f}usb{f}usb-a{f}");
    let e = run(rig.api.queue_add_picture(r)).expect_err("needs setup");
    assert_eq!(e.kind, ApiErrorKind::Refused);
    assert_eq!(e.code, Some("printer_needs_setup"));
    assert!(items(&rig).is_empty(), "nothing was queued");
}

#[test]
fn a_roll_change_asks_and_continue_prints() {
    let mut rig = rig();
    // The Print screen printed a 50 mm label on the first printer.
    let c = choice(&rig, 0);
    run(rig.api.queue_note_loaded(c, 50_000, 30_000)).expect("noted");
    add(&rig, 0, 1, false);
    let _yes = port(&mut rig, true);
    run(rig.api.queue_print_all(PrintScopeView::All, true)).expect("released");
    let deadline = Instant::now() + Duration::from_secs(30);
    let printer = loop {
        let groups = run(rig.api.queue_groups()).expect("groups");
        if let Some(g) = groups
            .iter()
            .find(|g| matches!(g.state, GroupStateView::MediaChange { .. }))
        {
            break g.printer;
        }
        assert!(Instant::now() < deadline, "no roll question: {groups:?}");
        std::thread::sleep(Duration::from_millis(60));
    };
    assert_eq!(printed(&rig), vec![0, 0], "waits for the roll");
    let yes = port(&mut rig, true);
    let out = run(rig.api.queue_continue_group(printer)).expect("continued");
    assert_eq!(out, QueueRelease::Released);
    assert_eq!(yes.summaries()[0].kind(), ConfirmKind::ContinueQueueGroup);
    assert!(
        yes.summaries()[0].roll.is_some(),
        "the window names the roll"
    );
    wait_printed(&rig, &[1, 0]);
}

#[test]
fn a_single_print_and_a_release_do_not_share_a_printer() {
    let mut rig = rig();
    add(&rig, 0, 1, false);
    let yes = port(&mut rig, true);
    // The Print screen is sending: the release refuses before any window.
    super::queue::TEST_SENDER.with(|s| s.set(true));
    let e = run(rig.api.queue_print_all(PrintScopeView::All, true)).expect_err("busy");
    assert_eq!((e.kind, e.code), (ApiErrorKind::Busy, Some("printer_busy")));
    assert_eq!(yes.asked.get(), 0);
    super::queue::TEST_SENDER.with(|s| s.set(false));
    // The queue is idle: the Print screen may send.
    assert!(!run(rig.api.queue_sending()).expect("read"));
    let out = run(rig.api.queue_print_all(PrintScopeView::All, true)).expect("released");
    assert_eq!(out, QueueRelease::Released);
    wait_printed(&rig, &[1, 0]);
}

#[test]
fn a_failed_picture_pauses_only_its_printer() {
    super::pack_tests::PAPER_OUT.with(|p| p.set(Some(1)));
    let mut rig = rig();
    super::pack_tests::PAPER_OUT.with(|p| p.set(None));
    // Printer 0 of the rig runs out of paper after one label; find it by its device.
    add(&rig, 0, 3, false);
    add(&rig, 1, 3, false);
    let _yes = port(&mut rig, true);
    run(rig.api.queue_print_all(PrintScopeView::All, true)).expect("released");
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        let groups = run(rig.api.queue_groups()).expect("groups");
        let held = groups.iter().filter(|g| g.state.held()).count();
        let running = groups
            .iter()
            .filter(|g| g.state == GroupStateView::Running)
            .count();
        // The device prints its labels before the queue records the item as done, so wait for
        // both item states as well as the group states and the label count.
        let list = items(&rig);
        let has = |state| list.iter().any(|i| i.state == state);
        if held == 1
            && running == 1
            && printed(&rig).contains(&3)
            && has(ItemStateView::Failed)
            && has(ItemStateView::Done)
        {
            break;
        }
        assert!(Instant::now() < deadline, "{groups:?} {list:?}");
        std::thread::sleep(Duration::from_millis(80));
    }
    let list = items(&rig);
    // The failed item says why (no value in the reason), and Try again asks nothing: it makes the
    // item wait again, keeping the copies already sent. The next Print all retries it (Q16).
    let failed = list
        .iter()
        .find(|i| i.state == ItemStateView::Failed)
        .expect("a failed item")
        .clone();
    let reason = failed.failure.clone().expect("a reason");
    assert!(!reason.as_str().is_empty());
    let printer = failed.shares[0].printer;
    run(rig.api.queue_resume_item(failed.item)).expect("retried");
    let again = items(&rig)
        .into_iter()
        .find(|i| i.item == failed.item)
        .expect("the item waits again");
    assert_eq!(again.state, ItemStateView::Waiting);
    assert!(again.failure.is_none(), "the reason is gone");
    // The fault is on device 0. Refill it before the confirmed retry so this test
    // exercises the remaining copies instead of waiting for an empty printer.
    rig.devices[0].reload_media();
    let out = run(rig
        .api
        .queue_print_all(PrintScopeView::Printer(printer), true))
    .expect("retried in a release");
    assert_eq!(out, QueueRelease::Released);
    // The retry sends the remaining copies without repeating the first label.
    let at = rig
        .printers
        .iter()
        .position(|p| *p == printer)
        .expect("the printer of the rig");
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let now = items(&rig)
            .into_iter()
            .find(|i| i.item == failed.item)
            .expect("still there");
        if now.state == ItemStateView::Done {
            assert_eq!(printed(&rig)[at], 3);
            break;
        }
        assert!(Instant::now() < deadline, "{now:?}");
        std::thread::sleep(Duration::from_millis(80));
    }
}

#[test]
fn the_quiet_actions_change_the_queue_and_ask_nothing() {
    let mut rig = rig();
    let picture = add(&rig, 0, 2, false);
    let second = add(&rig, 1, 1, false);
    let port = Rc::new(TestPort::person(true));
    rig.set_port(port.clone());
    // Copies: a picture that has not started can take more.
    let gap = run(rig.api.queue_set_copies(picture, 3)).expect("copies");
    assert!(!gap);
    let list = items(&rig);
    assert_eq!(list[0].copies, 3);
    // Move within its printer's order (the second picture is on the other printer).
    run(rig.api.queue_move(second, None)).expect("moved");
    // Hold one printer only; the other goes on.
    let groups = run(rig.api.queue_groups()).expect("groups");
    let held = groups[0].printer;
    run(rig.api.queue_pause_group(held)).expect("paused");
    let groups = run(rig.api.queue_groups()).expect("groups");
    assert!(groups.iter().any(|g| g.printer == held && g.state.held()));
    assert!(
        groups
            .iter()
            .any(|g| g.printer != held && g.state == GroupStateView::Running)
    );
    // Clear done takes nothing (nothing ended); remove takes the item; clear the rest.
    run(rig.api.queue_clear_done()).expect("clear done");
    assert_eq!(items(&rig).len(), 2);
    run(rig.api.queue_remove(picture)).expect("removed");
    assert_eq!(items(&rig).len(), 1);
    run(rig.api.queue_pause()).expect("paused");
    run(rig.api.queue_clear()).expect("cleared");
    assert!(items(&rig).is_empty());
    // None of them opened a window: they send no label.
    assert_eq!(port.asked.get(), 0, "a quiet action asked the person");
    assert_eq!(printed(&rig), vec![0, 0], "nothing was sent");
}

#[test]
fn a_single_print_starting_during_the_dialog_keeps_the_release_from_sending() {
    let mut rig = rig();
    add(&rig, 0, 1, false);
    // The Print screen starts its single label while the person is still in the window.
    let hooked: Rc<dyn ConfirmPort> = Rc::new(SpyPort::new(true, || {
        super::queue::TEST_SENDER.with(|s| s.set(true));
    }));
    rig.set_port(hooked);
    let e = run(rig.api.queue_print_all(PrintScopeView::All, true)).expect_err("busy");
    super::queue::TEST_SENDER.with(|s| s.set(false));
    assert_eq!((e.kind, e.code), (ApiErrorKind::Busy, Some("printer_busy")));
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(printed(&rig), vec![0, 0], "nothing was released");
    assert_eq!(items(&rig).len(), 1, "the item still waits");
}

#[test]
fn a_release_in_flight_is_reported_as_sending() {
    let mut rig = rig();
    add(&rig, 0, 1, false);
    // The person takes a moment in the window, so the release outlives a poll or two.
    let slow: Rc<dyn ConfirmPort> = Rc::new(SpyPort::new(true, || {
        std::thread::sleep(Duration::from_millis(40))
    }));
    rig.set_port(slow);
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let (out, seen) = rt.block_on(async {
        let mut release = std::pin::pin!(rig.api.queue_print_all(PrintScopeView::All, true));
        let mut seen = false;
        let out = loop {
            tokio::select! {
                out = &mut release => break out,
                () = tokio::time::sleep(Duration::from_millis(1)) => {
                    if rig.api.queue_sending().await.expect("ask") {
                        seen = true;
                    }
                }
            }
        };
        (out, seen)
    });
    assert_eq!(out.expect("released"), QueueRelease::Released);
    assert!(
        seen,
        "the queue counts as sending from the start of the release"
    );
}

#[test]
fn the_queue_reports_sending_while_a_picture_prints() {
    // A printer that prints slowly keeps the picture Printing: the test does not need it to
    // finish, only the state the Print screen's check reads.
    super::pack_tests::SLOW.with(|s| s.set(Some(1)));
    let mut rig = rig();
    super::pack_tests::SLOW.with(|s| s.set(None));
    add(&rig, 0, 2, false);
    let _yes = port(&mut rig, true);
    run(rig.api.queue_print_all(PrintScopeView::All, true)).expect("released");
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if run(rig.api.queue_sending()).expect("ask") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the queue never said it was sending"
        );
        std::thread::sleep(Duration::from_millis(40));
    }
    rig.engine.shutdown();
}

#[test]
fn closing_the_drawer_mid_print_keeps_the_queue_and_prints_once() {
    // A slow printer keeps the picture Printing while the drawer closes; its clock is advanced
    // below, so every copy still goes out exactly once.
    super::pack_tests::SLOW.with(|s| s.set(Some(1)));
    let mut rig = rig();
    super::pack_tests::SLOW.with(|s| s.set(None));
    // A secret item: it has no record on disk, so a manager torn down mid-print would lose it.
    add(&rig, 0, 3, true);
    let _yes = port(&mut rig, true);
    run(rig.api.queue_print_all(PrintScopeView::All, true)).expect("released");
    let deadline = Instant::now() + Duration::from_secs(20);
    while !matches!(
        items(&rig).first().map(|i| i.state),
        Some(ItemStateView::Printing)
    ) {
        assert!(
            Instant::now() < deadline,
            "the picture never started printing"
        );
        std::thread::sleep(Duration::from_millis(40));
    }
    // The drawer closes while the item prints: this is exactly what its drop asks.
    rig.api.release_engine();
    assert!(
        rig.engine.is_running(),
        "the engine must stay while the queue prints"
    );
    let list = items(&rig);
    assert_eq!(list.len(), 1, "the secret item is still in the queue");
    assert!(list[0].secret_present);
    // Reopening the drawer reads the queue again; the printer's clock moves the copies out, and
    // every copy goes out once.
    let deadline = Instant::now() + Duration::from_secs(20);
    while printed(&rig) != vec![3, 0] {
        rig.devices[0].advance_time(Duration::from_secs(1));
        assert!(Instant::now() < deadline, "{:?} != [3, 0]", printed(&rig));
        std::thread::sleep(Duration::from_millis(40));
    }
    assert_eq!(printed(&rig), vec![3, 0], "nothing was printed twice");
    assert_eq!(
        items(&rig).len(),
        1,
        "the item is still held after it ended"
    );
}

#[test]
fn a_single_print_before_the_queue_starts_still_asks_for_the_roll() {
    let mut rig = rig();
    let printer = choice(&rig, 0);
    rig.engine.shutdown();
    assert!(!rig.engine.is_running());
    // The single print of a 50 mm label happens before the queue is used at all.
    run(rig.api.queue_note_loaded(printer, 50_000, 30_000)).expect("noted");
    assert!(
        !rig.engine.is_running(),
        "noting a size does not build the engine"
    );
    // The first queued picture is 40 mm: the queue must ask about the roll.
    add(&rig, 0, 1, false);
    let _yes = port(&mut rig, true);
    run(rig.api.queue_print_all(PrintScopeView::All, true)).expect("released");
    let deadline = Instant::now() + Duration::from_secs(30);
    let printer = loop {
        let groups = run(rig.api.queue_groups()).expect("groups");
        if let Some(g) = groups
            .iter()
            .find(|g| matches!(g.state, GroupStateView::MediaChange { .. }))
        {
            break g.printer;
        }
        assert!(Instant::now() < deadline, "no roll question: {groups:?}");
        std::thread::sleep(Duration::from_millis(60));
    };
    assert_eq!(printed(&rig), vec![0, 0], "waits for the roll");
    let _yes = port(&mut rig, true);
    let out = run(rig.api.queue_continue_group(printer)).expect("continued");
    assert_eq!(out, QueueRelease::Released);
    wait_printed(&rig, &[1, 0]);
}

/// The Bluetooth refusal happens before anything is kept: the queue stays empty for a
/// choice that carries the address fields and for a legacy choice that only carries
/// the Bluetooth device id.
#[test]
fn a_bluetooth_printer_is_refused_and_nothing_is_queued() {
    let rig = rig();
    let f = crate::printer_picker::FIELD;
    let mut r = request(&rig, 0, 1, false);
    r.printer = format!("b|ble:ble:x{f}ble{f}ble:x{f}generic-tspl-203");
    let e = run(rig.api.queue_add_picture(r)).expect_err("bluetooth");
    assert_eq!(e.kind, ApiErrorKind::Refused);
    assert_eq!(e.code, Some("printer_bluetooth_unsupported"));
    assert!(items(&rig).is_empty(), "nothing was queued");

    let mut r = request(&rig, 0, 1, false);
    r.printer = "b|ble:ble:legacy".into();
    let e = run(rig.api.queue_add_picture(r)).expect_err("legacy bluetooth");
    assert_eq!(e.code, Some("printer_bluetooth_unsupported"));
    assert!(items(&rig).is_empty(), "nothing was queued");
}
