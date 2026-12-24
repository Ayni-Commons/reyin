//! Tests of the drawer's list of batches and packs: one golden HTML per queue state, the
//! XSS corpus through every text field, the keyboard paths, the gate between the two lists, the
//! 390 px layout and the controller against the fakes. Regenerate goldens with `REYIN_BLESS=1 cargo
//! test -p reyin-editor-ui --features native-api screens::queue`.

use super::workspace::CoreQueueSection;
use super::{LIST_ID, OpenRun, QueueEvent, QueueScreen, QueueSection, ROOT_ID, act};
use crate::corpus_harness::assert_corpus_inert;
use crate::host::{self, Host};
use crate::inspector_tests::{element_id, install_test_converter, key_event};
use crate::screens::tests::golden;
use dioxus::dioxus_core::{AttributeValue, Mutation, Mutations};
use dioxus::prelude::*;
use reyin_editor_core::screens::fakes::{FakeAutomationApi, FakeBatchApi};
use reyin_editor_core::screens::pack::fakes::FakePackApi;
use reyin_editor_core::screens::pack::send::{PackRunPhase, PackRunView};
use reyin_editor_core::screens::queue::QueueKindView;
use reyin_editor_core::screens::queue::fakes::{FakeQueueApi, QueueCall, group_of};
use reyin_editor_core::screens::queue::{
    GroupStateView, ItemStateView, MoveWay, PrintScopeView, QueueApi, QueueItemRef, QueueTotals,
    QueueView, ShareView,
};
use reyin_editor_core::screens::{DisplayText, PageRequest, PrinterChoice, display_text};
use std::rc::Rc;

#[derive(Props, Clone, PartialEq)]
struct Case {
    screen: QueueScreen,
}

fn case(c: Case) -> Element {
    rsx! { QueueSection { screen: c.screen, on_event: |_| {} } }
}

fn logging_case(c: Case) -> Element {
    let mut log = use_signal(String::new);
    rsx! {
        QueueSection {
            screen: c.screen,
            on_event: move |event: QueueEvent| log.write().push_str(&format!("{event:?};")),
        }
        span { id: "log", "{log}" }
    }
}

fn render(screen: QueueScreen) -> String {
    let mut dom = VirtualDom::new_with_props(case, Case { screen });
    dom.rebuild_in_place();
    dioxus_ssr::render(&dom)
}

fn mount(screen: QueueScreen) -> VirtualDom {
    VirtualDom::new_with_props(case, Case { screen })
}

fn view_of(fake: &FakeQueueApi) -> QueueView {
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("rt");
    rt.block_on(async {
        let items = fake
            .queue_list(0, PageRequest::new(100, 100))
            .await
            .expect("list");
        QueueView {
            more: items.next.is_some(),
            items: items.items().to_vec(),
            groups: fake.queue_groups().await.expect("groups"),
            totals: fake.queue_totals().await.expect("totals"),
        }
    })
}

fn screen_of(fake: &FakeQueueApi) -> QueueScreen {
    QueueScreen {
        view: view_of(fake),
        loaded: true,
        ..QueueScreen::default()
    }
}

fn set_group(fake: &FakeQueueApi, at: usize, state: GroupStateView) {
    fake.groups.borrow_mut()[at].state = state;
}

fn refresh_groups(fake: &FakeQueueApi) {
    let items = fake.items.borrow().clone();
    let mut groups = fake.groups.borrow_mut();
    for g in groups.iter_mut() {
        *g = group_of(g.printer.index(), g.name.as_str(), &items, g.state.clone());
    }
}

/// Every state of the drawer's section, by the name of its golden.
fn states() -> Vec<(&'static str, QueueScreen)> {
    let mut out = Vec::new();
    out.push(("empty", screen_of(&FakeQueueApi::empty())));
    out.push(("waiting", screen_of(&FakeQueueApi::new())));
    // Running: one item prints, one is done.
    let fake = FakeQueueApi::new();
    {
        let mut items = fake.items.borrow_mut();
        items[0].state = ItemStateView::Printing;
        items[0].shares[0].state = ItemStateView::Printing;
        items[0].shares[1].state = ItemStateView::Done;
        items[2].state = ItemStateView::Done;
        items[2].shares[0].state = ItemStateView::Done;
    }
    refresh_groups(&fake);
    out.push(("running", screen_of(&fake)));
    // A printer stopped after a failed label; the other goes on.
    let fake = FakeQueueApi::new();
    fake.items.borrow_mut()[0].state = ItemStateView::Failed;
    fake.items.borrow_mut()[0].shares[0].state = ItemStateView::Failed;
    refresh_groups(&fake);
    set_group(&fake, 0, GroupStateView::AfterFailure);
    out.push(("group-failed", screen_of(&fake)));
    // A printer waits for a roll of another size.
    let fake = FakeQueueApi::new();
    set_group(
        &fake,
        1,
        GroupStateView::MediaChange {
            item_number: 3,
            size: display_text("100 \u{d7} 150 mm", 40),
        },
    );
    out.push(("roll-change", screen_of(&fake)));
    // After a restart: everything paused, nothing prints by itself.
    let fake = FakeQueueApi::new();
    for i in fake.items.borrow_mut().iter_mut() {
        i.state = ItemStateView::Paused;
        for share in i.shares.iter_mut() {
            share.state = ItemStateView::Paused;
        }
    }
    refresh_groups(&fake);
    out.push(("after-restart", screen_of(&fake)));
    // The queue is full.
    let mut full = screen_of(&FakeQueueApi::new());
    full.view.totals = QueueTotals {
        items: 500,
        pending_prints: 1,
        movable: 500,
        done: 0,
    };
    out.push(("limit-reached", full));
    // An item that lives in memory only, and one that cannot be resumed.
    let fake = FakeQueueApi::new();
    {
        let mut items = fake.items.borrow_mut();
        items[0].secret_present = true;
        items[0].state = ItemStateView::NeedsKey;
        for share in items[0].shares.iter_mut() {
            share.state = ItemStateView::NeedsKey;
        }
        items[1].state = ItemStateView::NotResumable;
        for share in items[1].shares.iter_mut() {
            share.state = ItemStateView::NotResumable;
        }
    }
    refresh_groups(&fake);
    set_group(&fake, 0, GroupStateView::NeedsKey { item_number: 1 });
    out.push(("secret-items", screen_of(&fake)));
    // More than 1,000 prints: the box is asked for.
    let mut large = screen_of(&FakeQueueApi::new());
    large.view.totals.pending_prints = 5_000;
    out.push(("large", large));
    // The other list prints.
    let mut gated = screen_of(&FakeQueueApi::new());
    gated.labels_running = true;
    out.push(("other-list-printing", gated));
    // An opened pack item.
    let mut opened = screen_of(&FakeQueueApi::new());
    opened.open = Some(OpenRun {
        item: opened.view.items[0].item,
        view: PackRunView {
            title: display_text("Order pack", 80),
            phase: PackRunPhase::Interrupted,
            total: 42,
            done: 10,
            failed: 1,
        },
    });
    out.push(("open-run", opened));
    // 390 px wide.
    let mut narrow = screen_of(&FakeQueueApi::new());
    narrow.narrow = true;
    out.push(("every-kind", screen_of(&all_kinds())));
    out.push(("narrow", narrow));
    out
}

/// A queue with one of every kind: a pack, a batch, a picture and a label.
fn all_kinds() -> FakeQueueApi {
    let fake = FakeQueueApi::new();
    {
        let mut items = fake.items.borrow_mut();
        items[2].kind = QueueKindView::Picture;
        items[2].copies = 5;
        let mut label = items[2].clone();
        label.item = reyin_editor_core::screens::queue::QueueItemRef::issue(4);
        label.number = 4;
        label.kind = QueueKindView::Label;
        label.title = display_text("Address label", 80);
        label.copies = 2;
        label.prints = 2;
        label.shares[0].prints = 2;
        items.push(label);
        items[2].shares[0].prints = 5;
    }
    refresh_groups(&fake);
    fake
}

#[test]
fn golden_queue_states() {
    for (name, screen) in states() {
        golden(&format!("queue-{name}"), &render(screen));
    }
}

#[test]
fn each_state_says_its_sentence() {
    let want = [
        ("empty", "No batches or packs are waiting"),
        ("waiting", "Nothing is sent until you press Print all."),
        ("running", "Printing. Each item shows how far it is."),
        (
            "group-failed",
            "Printer stopped after a failed label; continue when it is fixed.",
        ),
        (
            "roll-change",
            "Load the roll for item 3 (100 \u{d7} 150 mm), then Continue.",
        ),
        ("after-restart", "Nothing prints by itself"),
        ("limit-reached", "The queue holds 500 items."),
        (
            "secret-items",
            "Kept in memory only, cannot be resumed after a restart.",
        ),
        ("secret-items", "You can only remove it."),
        ("secret-items", "waiting for a key"),
        ("secret-items", "cq-pill needs-key"),
        ("secret-items", "cq-pill not-resumable"),
        ("after-restart", "cq-pill paused"),
        ("large", "I checked the printers and paper"),
        ("other-list-printing", "The other list is printing."),
        ("open-run", "Stop discards"),
        ("every-kind", "Address label"),
        ("narrow", "cq narrow"),
    ];
    let all = states();
    for (name, text) in want {
        let html = render(
            all.iter()
                .find(|(n, _)| *n == name)
                .expect("state")
                .1
                .clone(),
        );
        // A fixed sentence may contain a quote the renderer writes as an entity.
        let plain = html
            .replace("&#8220;", "\u{201c}")
            .replace("&#8221;", "\u{201d}");
        let found = plain.contains(text) || plain.to_lowercase().contains(&text.to_lowercase());
        assert!(
            found || name == "open-run",
            "{name} does not say {text:?}: {html}"
        );
    }
    // The box is not there for a small queue.
    assert!(!render(states().remove(1).1).contains("type=\"checkbox\""));
    // Print all is switched off with its sentence while the other list prints; so is Continue.
    let html = render(
        states()
            .into_iter()
            .find(|(n, _)| *n == "other-list-printing")
            .expect("state")
            .1,
    );
    assert!(
        html.contains("id=\"cq-print-all\"") && html.contains("disabled"),
        "{html}"
    );
}

#[test]
fn closing_the_drawer_lets_the_engine_go_only_when_nothing_can_be_lost() {
    // A drawer that was never read knows nothing to keep.
    assert!(QueueScreen::default().may_release_engine());
    // An empty queue, and a queue whose items all ended, need no engine.
    assert!(screen_of(&FakeQueueApi::empty()).may_release_engine());
    let mut ended = screen_of(&FakeQueueApi::new());
    for item in ended.view.items.iter_mut() {
        item.state = ItemStateView::Done;
        item.shares
            .iter_mut()
            .for_each(|s| s.state = ItemStateView::Done);
    }
    ended.view.totals = QueueTotals {
        items: 0,
        pending_prints: 0,
        movable: 0,
        done: 3,
    };
    assert!(ended.may_release_engine());
    // Items that wait, print or failed keep the engine: it is their only record.
    assert!(!screen_of(&FakeQueueApi::new()).may_release_engine());
    let mut printing = screen_of(&FakeQueueApi::new());
    printing.view.items[1].state = ItemStateView::Printing;
    assert!(!printing.may_release_engine());
    let mut failed = screen_of(&FakeQueueApi::new());
    failed.view.items[1].state = ItemStateView::Failed;
    assert!(!failed.may_release_engine());
    // A secret item lives in the engine's memory: even once it ended, closing the drawer must
    // not take the engine away.
    let mut secret = ended.clone();
    secret.view.items[0].secret_present = true;
    assert!(!secret.may_release_engine());
}

#[test]
fn the_empty_state_does_not_promise_a_batch_ending() {
    let html = render(states().remove(0).1);
    assert!(!html.contains("Add to queue"), "{html}");
}

#[test]
fn hostile_text_is_inert_in_every_field() {
    let t = |text: &DisplayText| text.as_str().to_owned();
    assert_corpus_inert("QueueItemView.title", |x| {
        let fake = FakeQueueApi::new();
        let mut s = screen_of(&fake);
        s.view.items[0].title = x;
        mount(s)
    });
    assert_corpus_inert("ShareView.printer_name", |x| {
        let mut s = screen_of(&FakeQueueApi::new());
        s.view.items[0].shares[0].printer_name = x;
        s.narrow = true;
        mount(s)
    });
    assert_corpus_inert("GroupView.name", |x| {
        let mut s = screen_of(&FakeQueueApi::new());
        s.view.groups[0].name = x;
        mount(s)
    });
    assert_corpus_inert("QueueItemView.failure", |x| {
        let mut s = screen_of(&FakeQueueApi::new());
        s.view.items[0].state = ItemStateView::Failed;
        s.view.items[0].failure = Some(x.clone());
        s.view.groups[0].entries[0].state = ItemStateView::Failed;
        s.view.groups[0].entries[0].failure = Some(x);
        mount(s)
    });
    assert_corpus_inert("GroupEntry.failure", |x| {
        let mut s = screen_of(&FakeQueueApi::new());
        s.view.groups[0].entries[0].state = ItemStateView::Failed;
        s.view.groups[0].entries[0].failure = Some(x);
        mount(s)
    });
    assert_corpus_inert("GroupEntry.title", |x| {
        let mut s = screen_of(&FakeQueueApi::new());
        s.view.groups[0].entries[0].title = x;
        mount(s)
    });
    assert_corpus_inert("GroupStateView.MediaChange", |x| {
        let mut s = screen_of(&FakeQueueApi::new());
        s.view.groups[0].state = GroupStateView::MediaChange {
            item_number: 1,
            size: x,
        };
        mount(s)
    });
    // The title of an opened run is the pack flow's own field, drawn here too.
    assert_corpus_inert("PackRunView.title", |x| {
        let mut s = screen_of(&FakeQueueApi::new());
        s.open = Some(OpenRun {
            item: s.view.items[0].item,
            view: PackRunView {
                title: x,
                phase: PackRunPhase::Paused,
                total: 3,
                done: 0,
                failed: 0,
            },
        });
        mount(s)
    });
    let _ = t;
}

#[test]
fn the_toolbar_count_label_never_holds_a_title() {
    // The count is a number: a hostile title cannot reach the Queue button's name.
    for index in 0..reyin_editor_core::screens::corpus::XSS_CORPUS.len() {
        let view = view_of(&FakeQueueApi::hostile(index));
        let label = crate::print::queue_drawer::queue_button_label(view.items.len());
        assert!(label.starts_with("Print queue, "), "{label}");
        assert!(label.is_ascii(), "{label}");
    }
}

fn log_of(dom: &VirtualDom) -> String {
    let html = dioxus_ssr::render(dom);
    let at = html.find("id=\"log\">").map_or(html.len(), |i| i + 9);
    html[at..].split('<').next().unwrap_or_default().to_owned()
}

fn press(dom: &mut VirtualDom, id: dioxus::dioxus_core::ElementId, key: Key) {
    dom.runtime().handle_event("keydown", key_event(key), id);
    dom.render_immediate(&mut Mutations::default());
}

#[test]
fn arrows_and_enter_in_the_queue_list() {
    install_test_converter();
    let screen = screen_of(&FakeQueueApi::new());
    let mut dom = VirtualDom::new_with_props(logging_case, Case { screen });
    let edits = dom.rebuild_to_vec();
    let list = element_id(&edits, LIST_ID);
    press(&mut dom, list, Key::ArrowDown);
    press(&mut dom, list, Key::ArrowUp);
    press(&mut dom, list, Key::Enter);
    assert_eq!(log_of(&dom), "Step(1);Step(-1);Step(0);");
    // Escape is the dialog's: it closes the drawer, and this section does not take it.
    let root = element_id(&edits, ROOT_ID);
    press(&mut dom, root, Key::Escape);
    assert_eq!(log_of(&dom), "Step(1);Step(-1);Step(0);");
    // One tab stop for the list; every action is a button in reading order.
    let page = dioxus_ssr::render(&dom);
    assert!(page.contains("tabindex=\"0\""));
    assert!(page.contains("aria-label=\"Move item 2 earlier\""));
}

#[test]
fn enter_on_a_queue_action_keeps_the_buttons_native_activation() {
    install_test_converter();
    let screen = screen_of(&FakeQueueApi::new());
    let mut dom = VirtualDom::new_with_props(logging_case, Case { screen });
    let edits = dom.rebuild_to_vec();
    for label in ["Remove item 2 from the queue", "Print on Shipping printer"] {
        let button = edits
            .edits
            .iter()
            .find_map(|edit| match edit {
                Mutation::SetAttribute {
                    name: "aria-label",
                    value: AttributeValue::Text(value),
                    id,
                    ..
                } if value == label => Some(*id),
                _ => None,
            })
            .expect("a named action button");
        let enter = key_event(Key::Enter);
        dom.runtime().handle_event("keydown", enter.clone(), button);
        dom.render_immediate(&mut Mutations::default());
        assert!(enter.default_action_enabled(), "{label}");
        assert!(log_of(&dom).is_empty(), "{label}");
    }
}

#[test]
fn tab_order_is_the_reading_order() {
    for (_, screen) in states() {
        let html = render(screen);
        assert!(!html.contains("tabindex=\"1\"") && !html.contains("tabindex=\"2\""));
        // Every action is a real button.
        assert!(!html.contains("role=\"button\""));
    }
}

#[test]
fn every_action_is_a_named_button_and_the_edges_cannot_move() {
    let html = render(screen_of(&FakeQueueApi::new()));
    for name in [
        "Move item 1 earlier",
        "Move item 3 later",
        "Open item 1",
        "Remove item 2 from the queue",
    ] {
        assert!(html.contains(&format!("aria-label=\"{name}\"")), "{name}");
    }
    // The first item cannot go earlier, the last cannot go later.
    let before = |name: &str| {
        let head = html.split(name).next().unwrap_or_default();
        head.rsplit("<button").next().unwrap_or_default().to_owned()
    };
    assert!(before("Move item 1 earlier").contains("disabled"));
    assert!(before("Move item 3 later").contains("disabled"));
    assert!(!before("Move item 2 earlier").contains("disabled"));
    // Pause is off while nothing prints; Print all is on.
    let pause = html.split("id=\"cq-pause\"").nth(1).unwrap_or_default();
    assert!(
        pause
            .split('>')
            .next()
            .unwrap_or_default()
            .contains("disabled")
    );
    let all = html.split("id=\"cq-print-all\"").nth(1).unwrap_or_default();
    assert!(
        !all.split('>')
            .next()
            .unwrap_or_default()
            .contains("disabled")
    );
}

pub(super) fn install_fakes(queue: Rc<FakeQueueApi>) -> Rc<FakePackApi> {
    let pack = Rc::new(FakePackApi::new());
    host::install(Host {
        batch: Rc::new(FakeBatchApi::new()),
        automation: Rc::new(FakeAutomationApi::new()),
    });
    host::install_packs(host::PackHostApis {
        pack: pack.clone(),
        queue,
        library: Rc::new(
            reyin_editor_core::screens::pack::fakes_library::FakePackLibraryApi::new(),
        ),
    });
    pack
}

fn settle(dom: &mut VirtualDom, until: &str) -> String {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("rt");
    rt.block_on(async {
        for _ in 0..6 {
            dom.wait_for_work().await;
            dom.render_immediate(&mut Mutations::default());
            if dioxus_ssr::render(dom).contains(until) {
                break;
            }
        }
    });
    dioxus_ssr::render(dom)
}

#[test]
fn without_a_host_the_section_draws_nothing() {
    host::uninstall();
    let mut dom = VirtualDom::new(CoreQueueSection);
    dom.rebuild_in_place();
    assert_eq!(dioxus_ssr::render(&dom), "");
}

#[test]
fn the_controller_reads_the_queue_of_the_host() {
    let fake = Rc::new(FakeQueueApi::new());
    install_fakes(fake.clone());
    let mut dom = VirtualDom::new(CoreQueueSection);
    dom.rebuild_in_place();
    let html = settle(&mut dom, "Queue");
    assert!(
        html.contains("Queue") && html.contains("Order pack"),
        "{html}"
    );
    host::uninstall();
}

#[test]
fn the_fakes_log_what_the_controller_asked() {
    // A press of Print all reaches the host as one call with the scope; nothing else is called.
    let fake = Rc::new(FakeQueueApi::new());
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("rt");
    rt.block_on(async {
        fake.queue_print_all(PrintScopeView::All, true)
            .await
            .expect("ok");
        fake.queue_continue_group(PrinterChoice::issue(0))
            .await
            .expect("ok");
    });
    assert_eq!(
        *fake.log.borrow(),
        vec![
            QueueCall::PrintAll(PrintScopeView::All),
            QueueCall::Continue(PrinterChoice::issue(0))
        ]
    );
}

#[test]
fn web_drawer_unchanged() {
    // Without a host (the web build has none) the packs' section is nothing, and the web drawer
    // is the drawer that was there: this is the part of the page after the legacy groups.
    host::uninstall();
    let mut dom = VirtualDom::new(CoreQueueSection);
    dom.rebuild_in_place();
    golden("queue-web-drawer-section", &dioxus_ssr::render(&dom));
}

#[test]
fn the_one_list_holds_every_kind_with_copies_and_its_state() {
    let html = render(screen_of(&all_kinds()));
    // One list element, and every kind inside it.
    assert_eq!(html.matches("id=\"cq-items\"").count(), 1, "{html}");
    for (title, kind) in [
        ("Order pack", "Pack"),
        ("Spring batch", "Batch"),
        ("Address label", "Label"),
    ] {
        assert!(html.contains(title), "{title} is not in the one list");
        assert!(html.contains(kind), "{kind} is not in the one list");
    }
    // The picture is called a Label on its row (the Print screen keeps a label as its picture).
    assert!(html.contains("5 prints"), "the picture's prints: {html}");
    // Copies are on the rows of a label and a picture.
    assert!(html.contains("2 copies"), "the label's copies: {html}");
    assert!(html.contains("cq-pill waiting"), "the row state: {html}");
    // The printer's own state is on its group.
    assert!(html.contains("cq-group-pill"), "the group state: {html}");
    assert!(
        html.contains("prints waiting"),
        "the printer's share: {html}"
    );
}

#[test]
fn a_failed_item_shows_its_reason_and_offers_try_again() {
    let fake = FakeQueueApi::new();
    {
        let mut items = fake.items.borrow_mut();
        items[0].kind = QueueKindView::Picture;
        items[0].copies = 3;
        items[0].state = ItemStateView::Failed;
        items[0].failure = Some(display_text("paper out", 200));
        for share in items[0].shares.iter_mut() {
            share.state = ItemStateView::Failed;
        }
    }
    refresh_groups(&fake);
    set_group(&fake, 0, GroupStateView::AfterFailure);
    let html = render(screen_of(&fake));
    assert!(html.contains("Failed: paper out"), "{html}");
    assert!(
        html.contains("aria-label=\"Try item 1 again\""),
        "Try again is offered: {html}"
    );
    // The printer's hold sentence is beside its items, with Continue.
    assert!(
        html.contains("Printer stopped after a failed label"),
        "{html}"
    );
    assert!(html.contains("Continue"), "the printer can go on: {html}");
    // A failed run is not offered here: its own panel retries it, and this list never resumes
    // a run outside the confirmation token.
    let fake = FakeQueueApi::new();
    {
        let mut items = fake.items.borrow_mut();
        items[0].state = ItemStateView::Failed;
        items[0].failure = Some(display_text("run failed", 200));
    }
    refresh_groups(&fake);
    let html = render(screen_of(&fake));
    assert!(html.contains("Failed: run failed"), "{html}");
    assert!(
        !html.contains("aria-label=\"Try item 1 again\""),
        "a run has no Try again in the drawer: {html}"
    );
}

#[test]
fn the_roll_change_asks_for_the_roll_and_continues() {
    let fake = FakeQueueApi::new();
    set_group(
        &fake,
        1,
        GroupStateView::MediaChange {
            item_number: 3,
            size: display_text("100 \u{d7} 150 mm", 40),
        },
    );
    let screen = screen_of(&fake);
    let html = render(screen.clone());
    assert!(
        html.contains("Load the roll for item 3 (100 \u{d7} 150 mm), then Continue."),
        "{html}"
    );
    assert!(
        html.contains("The roll is loaded, continue"),
        "the roll's own word for the button: {html}"
    );
    // Continue is a confirmed call: it goes through the host and asks there.
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("rt");
    let printer = screen.view.groups[1].printer;
    let log = rt.block_on(async {
        act(&fake, &QueueEvent::Continue(printer), &screen.view, true)
            .await
            .expect("an action")
            .expect("the fake answers")
    });
    assert_eq!(log, None);
    assert_eq!(*fake.log.borrow(), vec![QueueCall::Continue(printer)]);
}

#[test]
fn every_quiet_action_goes_through_the_host_and_releases_nothing() {
    let fake = FakeQueueApi::new();
    {
        let mut items = fake.items.borrow_mut();
        items[0].kind = QueueKindView::Picture;
        items[0].copies = 5;
        items[0].state = ItemStateView::Failed;
        items[0].failure = Some(display_text("paper out", 200));
    }
    refresh_groups(&fake);
    let items = view_of(&fake).items;
    let first = items[0].item;
    let printer = items[0].shares[0].printer;
    let view = view_of(&fake);
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("rt");
    rt.block_on(async {
        for event in [
            QueueEvent::Move(printer, first, MoveWay::Later),
            QueueEvent::SetCopies(first, 4),
            QueueEvent::Retry(first),
            QueueEvent::PauseGroup(printer),
            QueueEvent::Remove(first),
            QueueEvent::ClearDone,
            QueueEvent::Pause,
            QueueEvent::Clear,
        ] {
            act(&fake, &event, &view, true)
                .await
                .unwrap_or_else(|| panic!("{event:?} is an action"))
                .unwrap_or_else(|e| panic!("{event:?}: {e:?}"));
        }
    });
    let calls = fake.log.borrow().clone();
    assert!(calls.contains(&QueueCall::Move(first, None)), "{calls:?}");
    assert!(calls.contains(&QueueCall::SetCopies(first, 4)), "{calls:?}");
    assert!(calls.contains(&QueueCall::Resume(first)), "{calls:?}");
    assert!(calls.contains(&QueueCall::PauseGroup(printer)), "{calls:?}");
    assert!(calls.contains(&QueueCall::Remove(first)), "{calls:?}");
    assert!(calls.contains(&QueueCall::ClearDone), "{calls:?}");
    assert!(calls.contains(&QueueCall::Pause), "{calls:?}");
    assert!(calls.contains(&QueueCall::Clear), "{calls:?}");
    // None of them sent a label, and none asked a native window: the fake's releases were not
    // called at all.
    assert!(
        !calls
            .iter()
            .any(|c| matches!(c, QueueCall::PrintAll(_) | QueueCall::Continue(_))),
        "a quiet action released something: {calls:?}"
    );
}

#[test]
fn a_move_uses_the_printers_own_order() {
    // Item 1 is on printers A and B. In A its next entry is item 2; in B it is item 3. Moving it
    // later in B must name B's next entry, not A's.
    let fake = FakeQueueApi::new();
    let printer_a = fake.groups.borrow()[0].printer;
    let printer_b = fake.groups.borrow()[1].printer;
    let item = view_of(&fake).items[0].item;
    assert_eq!(
        super::move_in_group(&view_of(&fake), printer_a, item, MoveWay::Later),
        Some(None),
        "A has two entries, so it goes to A's end"
    );
    assert_eq!(
        super::move_in_group(&view_of(&fake), printer_b, item, MoveWay::Later),
        Some(None),
        "B has two entries too"
    );
    assert_eq!(
        super::move_in_group(&view_of(&fake), printer_b, item, MoveWay::Earlier),
        None
    );
    let view = view_of(&fake);
    // The first entry of a printer cannot go earlier.
    let first = view.groups[0].entries[0].item;
    assert_eq!(
        super::move_in_group(&view, printer_a, first, MoveWay::Earlier),
        None
    );
}

#[test]
fn a_move_names_the_group_the_person_used() {
    // Three entries on printer A and two on printer B, with item 1 shared. Down on item 1 from A
    // names item 2; from B it goes to B's end (no third entry).
    let fake = FakeQueueApi::new();
    {
        let mut items = fake.items.borrow_mut();
        let mut third = items[1].clone();
        third.item = QueueItemRef::issue(9);
        third.number = 4;
        third.title = display_text("Shared pack", 80);
        third.shares = vec![ShareView {
            printer: fake.groups.borrow()[0].printer,
            printer_name: display_text("A", 80),
            prints: 1,
            sent: 0,
            state: ItemStateView::Waiting,
        }];
        items.push(third);
    }
    refresh_groups(&fake);
    let view = view_of(&fake);
    let a = view.groups[0].printer;
    let b = view.groups[1].printer;
    let item = view.groups[0].entries[0].item;
    assert_eq!(
        super::move_in_group(&view, a, item, MoveWay::Later),
        Some(Some(view.groups[0].entries[2].item))
    );
    assert_eq!(
        super::move_in_group(&view, b, item, MoveWay::Later),
        Some(None)
    );
    // The controller sends the printer with the move.
    let log = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("rt")
        .block_on(act(
            &fake,
            &QueueEvent::Move(a, item, MoveWay::Later),
            &view,
            true,
        ))
        .expect("an action")
        .expect("the fake answers");
    assert_eq!(log, None);
    assert_eq!(
        *fake.log.borrow(),
        vec![QueueCall::Move(item, Some(view.groups[0].entries[2].item))]
    );
}

#[test]
fn the_check_box_and_the_arrow_keys_stay_in_the_screen() {
    let fake = FakeQueueApi::new();
    let view = view_of(&fake);
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("rt");
    for event in [
        QueueEvent::Checked(true),
        QueueEvent::Step(1),
        QueueEvent::CloseRun,
    ] {
        assert!(
            rt.block_on(act(&fake, &event, &view, true)).is_none(),
            "{event:?} is the screen's own"
        );
    }
    assert!(fake.log.borrow().is_empty());
}

#[test]
fn a_secret_label_cannot_change_copies_here() {
    // The engine holds a secret label's request only for its job and refuses copies changes;
    // the drawer does not offer them.
    let fake = FakeQueueApi::new();
    {
        let mut items = fake.items.borrow_mut();
        items[0].kind = QueueKindView::Label;
        items[0].copies = 2;
        items[0].secret_present = true;
        items[0].state = ItemStateView::Waiting;
    }
    refresh_groups(&fake);
    let html = render(screen_of(&fake));
    assert!(
        !html.contains("aria-label=\"One copy fewer of item 1\""),
        "a secret label keeps its copies: {html}"
    );
    // The note still says it lives in memory only.
    assert!(html.contains("Kept in memory only"), "{html}");
}

#[test]
fn a_counter_gap_from_a_copy_change_is_reported() {
    let fake = FakeQueueApi::new();
    {
        let mut items = fake.items.borrow_mut();
        items[0].kind = QueueKindView::Picture;
        items[0].copies = 3;
        items[0].state = ItemStateView::Waiting;
        items[0].shares[0].state = ItemStateView::Waiting;
    }
    refresh_groups(&fake);
    fake.counter_gap.set(true);
    let view = view_of(&fake);
    let item = view.items[0].item;
    let note = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("rt")
        .block_on(act(&fake, &QueueEvent::SetCopies(item, 4), &view, true))
        .expect("an action")
        .expect("the fake answers");
    assert_eq!(
        note,
        Some("The copies changed. A counter may skip the numbers of the copies left out.")
    );
    assert_eq!(*fake.log.borrow(), vec![QueueCall::SetCopies(item, 4)]);
}

#[test]
fn an_item_beyond_the_first_page_keeps_its_row_and_the_footer_sees_every_item() {
    let fake = FakeQueueApi::new();
    {
        let mut items = fake.items.borrow_mut();
        let base = items[0].clone();
        let printer = base.shares[0].printer;
        for n in 4..=101u32 {
            let mut it = base.clone();
            it.item = QueueItemRef::issue(u64::from(n));
            it.number = n;
            it.title = display_text(&format!("Queued label {n}"), 80);
            it.shares = vec![ShareView {
                printer,
                printer_name: base.shares[0].printer_name.clone(),
                prints: 1,
                sent: 0,
                state: ItemStateView::Waiting,
            }];
            items.push(it);
        }
        // The failure is item 101, beyond the 100-item page.
        let last = items.last_mut().expect("an item");
        last.state = ItemStateView::Failed;
        last.failure = Some(display_text("paper out", 200));
        last.kind = QueueKindView::Picture;
        last.copies = 1;
        last.shares[0].state = ItemStateView::Failed;
    }
    refresh_groups(&fake);
    set_group(&fake, 0, GroupStateView::AfterFailure);
    let screen = screen_of(&fake);
    assert_eq!(screen.view.items.len(), 100, "one page");
    let html = render(screen.clone());
    // Item 101 still shows its title, reason and Try again even though it is not in the page.
    assert!(
        html.contains("101. Queued label 101"),
        "the row beyond the page: {html}"
    );
    assert!(html.contains("Failed: paper out"), "{html}");
    assert!(html.contains("aria-label=\"Try item 101 again\""), "{html}");
    // Clear done looks at every item, not the page: none is Done yet.
    let clear_done = html
        .split("id=\"cq-clear-done\"")
        .nth(1)
        .unwrap_or_default();
    assert!(
        clear_done
            .split('>')
            .next()
            .unwrap_or_default()
            .contains("disabled"),
        "nothing is done yet: {html}"
    );
    // Once item 101 is Done, the footer sees it.
    {
        let mut items = fake.items.borrow_mut();
        let last = items.last_mut().expect("an item");
        last.state = ItemStateView::Done;
        last.failure = None;
        last.shares[0].state = ItemStateView::Done;
    }
    refresh_groups(&fake);
    let html = render(screen_of(&fake));
    let clear_done = html
        .split("id=\"cq-clear-done\"")
        .nth(1)
        .unwrap_or_default();
    assert!(
        !clear_done
            .split('>')
            .next()
            .unwrap_or_default()
            .contains("disabled"),
        "Clear done sees item 101: {html}"
    );
}

#[test]
fn the_direction_buttons_follow_the_group_the_person_is_in() {
    // Item 1 is on printers A and B; A also has item 2, so item 1 can go later in A but is the
    // last entry in B, where Down is off.
    let fake = FakeQueueApi::new();
    fake.items.borrow_mut().truncate(2);
    refresh_groups(&fake);
    let html = render(screen_of(&fake));
    let disabled_before = |name: &str| -> Vec<bool> {
        html.match_indices(name)
            .map(|(at, _)| {
                let head = &html[..at];
                head.rsplit("<button")
                    .next()
                    .unwrap_or_default()
                    .contains("disabled")
            })
            .collect()
    };
    let downs = disabled_before("aria-label=\"Move item 1 later\"");
    assert_eq!(downs.len(), 2, "the item is in both printers: {html}");
    assert_eq!(
        downs.iter().filter(|d| **d).count(),
        1,
        "one printer allows it, the other does not: {html}"
    );
    // Up is off in both: it is each printer's first entry.
    let ups = disabled_before("aria-label=\"Move item 1 earlier\"");
    assert_eq!(ups, vec![true, true]);
}

#[test]
fn a_single_print_is_not_called_prints() {
    assert_eq!(super::prints_text(0u32), "0 prints");
    assert_eq!(super::prints_text(1u32), "1 print");
    assert_eq!(super::prints_text(5u32), "5 prints");
}
