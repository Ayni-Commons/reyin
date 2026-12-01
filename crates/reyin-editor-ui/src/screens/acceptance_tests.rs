//! Acceptance of the pack, queue and key-pack screens: every screen of the
//! pack flow and of the drawer's list is drawn from the **hostile fakes** (every text field of every
//! reply is the same corpus string), for every string of the corpus, and the idle tree is checked by
//! the harness (no sink, no raw markup, property text escaped). The widths 1440, 1000 and 390 are
//! checked for the layout the view-model chooses. Nothing here draws a pixel: the host has no
//! webview, so the themes are proved by tokens-only stylesheets and the contrast tests.

use super::pack::editor::EditorScreen;
use super::pack::library::{LibraryScreen, SavePanel};
use super::pack::prompt::KeyBuffer;
use super::pack::{FileLoad, PackScreen, PackView, Sent};
use super::queue::{OpenRun, QueueScreen, QueueSection};
use crate::corpus_harness::assert_raw_corpus_inert;
use crate::layout::layout_mode;
use dioxus::prelude::*;
use reyin_editor_core::screens::batch::data_step::{
    DataParts, DataSummary, FormatChoice, HeaderChoice, HeaderWhy, RowView,
};
use reyin_editor_core::screens::batch::preview_step::PrinterView;
use reyin_editor_core::screens::corpus::XSS_CORPUS;
use reyin_editor_core::screens::pack::check::CheckLoad;
use reyin_editor_core::screens::pack::draft::PackDraft;
use reyin_editor_core::screens::pack::fakes::FakePackApi;
use reyin_editor_core::screens::pack::fakes_library::FakePackLibraryApi;
use reyin_editor_core::screens::pack::import::{ImportState, PackFileHandle, PackFileOpened};
use reyin_editor_core::screens::pack::key::{KeyPrompt, SecretInput};
use reyin_editor_core::screens::pack::library::{PackLibraryApi, SaveMatching};
use reyin_editor_core::screens::pack::send::PackRunPhase;
use reyin_editor_core::screens::pack::{PackApi, PackStep};
use reyin_editor_core::screens::queue::fakes::FakeQueueApi;
use reyin_editor_core::screens::queue::fakes::group_of;
use reyin_editor_core::screens::queue::{GroupStateView, ItemStateView, QueueApi, QueueView};
use reyin_editor_core::screens::{
    PackPlanHandle, PageRequest, PrinterChoice, TableHandle, display_text,
};
use std::future::Future;
use std::pin::pin;
use std::task::{Context, Poll, Waker};

/// Run a future that is ready at once (the fakes never wait).
fn ready<F: Future>(future: F) -> F::Output {
    let mut future = pin!(future);
    let mut cx = Context::from_waker(Waker::noop());
    match future.as_mut().poll(&mut cx) {
        Poll::Ready(value) => value,
        Poll::Pending => panic!("a fake never waits"),
    }
}

/// The place of a raw corpus string in the corpus (the fakes are seeded by place).
fn index_of(raw: &str) -> usize {
    XSS_CORPUS
        .iter()
        .position(|s| *s == raw)
        .expect("a corpus string")
}

// ---- the pack flow, drawn from FakePackApi::hostile -------------------------------------------

#[derive(Props, Clone, PartialEq)]
struct PackCase {
    screen: PackScreen,
}

/// The pack view with a key buffer provided as the workspace provides it.
fn pack_case(c: PackCase) -> Element {
    let buffer = KeyBuffer::new(use_signal(SecretInput::new), use_signal(|| 0_u32));
    use_context_provider(|| buffer);
    rsx! { PackView { screen: c.screen, on_event: |_| {} } }
}

fn mount_pack(screen: PackScreen) -> VirtualDom {
    VirtualDom::new_with_props(pack_case, PackCase { screen })
}

fn page() -> PageRequest {
    PageRequest::rows(20)
}

/// The data file of the flow, with the corpus string as its name, its columns and its cells.
fn hostile_file(raw: &str) -> FileLoad {
    FileLoad::Read(Box::new(DataSummary::from_parts(DataParts {
        table: TableHandle::issue(1),
        file_name: raw,
        format: FormatChoice::Csv,
        encoding: None,
        delimiter: None,
        unsure: None,
        header: HeaderChoice::Present,
        header_why: HeaderWhy::Default,
        header_needs_confirmation: false,
        rows: 12,
        columns: vec![raw, raw],
        size_bytes: 400,
        notes: Vec::new(),
        first_rows: vec![RowView::new(1, 2, &[raw, raw])],
    })))
}

/// Every screen of the pack flow, from the replies of the hostile fake `index` and the corpus string
/// in the printer, the file and the key prompt. The names say which screen it is.
fn pack_screens(index: usize, marked: bool) -> Vec<(&'static str, PackScreen)> {
    let raw = XSS_CORPUS[index];
    // With `marked`, each text that the fake does not seed (the printer, the file, the key label) gets
    // its own tag in front, so a screen that draws it can be told from one that draws another field.
    let tagged = |tag: &str| {
        if marked {
            format!("{tag}{raw}")
        } else {
            raw.to_owned()
        }
    };
    let api = FakePackApi::hostile(index);
    let table = TableHandle::issue(1);
    let plan = PackPlanHandle::issue(1);
    let mut base = PackScreen::new();
    let packs = ready(api.list_packs(0, page())).expect("packs");
    base.packs = packs.items().to_vec();
    base.printers = vec![PrinterView::new(
        PrinterChoice::issue(0),
        &tagged(TAG_PRINTER),
    )];
    let chosen = base.packs[0].pack;
    base.chosen = Some(chosen);
    base.file = hostile_file(&tagged(TAG_FILE));
    let mut out = Vec::new();
    // Step 1, with a pack picked.
    let mut picked = base.clone();
    picked.active_pack = Some(0);
    out.push(("pick", picked));
    // Step 1 ranked against a file chosen first.
    let mut ranked = base.clone();
    ranked.fits = Some(ready(api.rank_for(table)).expect("fits"));
    out.push(("fit", ranked));
    // Step 2: the file read.
    let mut file = base.clone();
    file.step = PackStep::File;
    out.push(("file", file));
    // Step 3: the shape, the members that miss a column and the printers.
    let mut matched = base.clone();
    matched.step = PackStep::Match;
    matched.shape = Some(ready(api.shape_check(chosen, table)).expect("shape"));
    matched.cards = ready(api.member_match(chosen, table)).expect("cards");
    matched.roles = ready(api.printer_roles(chosen)).expect("roles");
    out.push(("match", matched));
    // Step 4: the plan, the jobs, the entries, the left-out entries.
    let summary = ready(
        api.plan_pack(reyin_editor_core::screens::pack::PackRequest {
            pack: chosen,
            table,
        }),
    )
    .expect("plan");
    let groups = ready(api.pack_groups(plan, 0, page())).expect("groups");
    let group = groups.items()[0].group;
    let mut checked = base.clone();
    checked.step = PackStep::Check;
    checked.load = CheckLoad::Ready(Box::new(summary.clone()));
    checked.groups = groups.items().to_vec();
    checked.group = Some(group);
    checked.entries = ready(api.pack_entries(plan, group, 0, page()))
        .expect("entries")
        .items()
        .to_vec();
    checked.problems = ready(api.pack_problem_entries(plan, 0, page()))
        .expect("problems")
        .items()
        .to_vec();
    out.push(("check", checked.clone()));
    // The same at 390 px: the entries are cards.
    let mut narrow = checked.clone();
    narrow.narrow = true;
    out.push(("check-narrow", narrow));
    // Step 5, and the answers after it.
    let mut send = checked.clone();
    send.step = PackStep::Send;
    out.push(("send", send.clone()));
    let mut added = send.clone();
    added.sent = Sent::Queued { created: true };
    out.push(("added", added));
    let mut running = send.clone();
    running.sent = Sent::Running { created: true };
    running.run = Some(
        ready(api.pack_run_status(reyin_editor_core::screens::PackRunRef::issue(1))).expect("run"),
    );
    out.push(("running", running));
    // The runs a restart left, offered when the workspace opens.
    let mut waiting = base.clone();
    waiting.recovered = ready(api.recovered_runs()).expect("recovered");
    out.push(("recovered", waiting));
    // A pack that asks for a key at print time: the prompt label is text from the pack.
    let mut key_summary = summary;
    key_summary.secret_present = true;
    key_summary.key_prompt = Some(KeyPrompt::new(&tagged(TAG_KEY), true));
    let mut key = checked;
    key.step = PackStep::Send;
    key.load = CheckLoad::Ready(Box::new(key_summary));
    out.push(("key-prompt", key));
    // The pack library: the editor for a new pack and for a saved one (locked key parts
    // and a design kept as it is), the import review, a file problem, and the save panel.
    let lib = FakePackLibraryApi::hostile(index);
    let choices = ready(lib.template_choices()).expect("choices");
    let mut editor = base.clone();
    editor.library = Some(LibraryScreen::Editor(Box::new(EditorScreen::new_pack(
        choices.clone(),
    ))));
    out.push(("editor", editor));
    let draft = ready(lib.open_pack_for_edit(chosen)).expect("draft");
    let mut edit = EditorScreen::new_pack(choices);
    edit.draft = draft.clone();
    edit.target = reyin_editor_core::screens::pack::library::SaveTarget::Edit(chosen);
    edit.problems = ready(lib.check_pack_draft(PackDraft::blank())).expect("problems");
    let mut edit_screen = base.clone();
    edit_screen.library = Some(LibraryScreen::Editor(Box::new(edit)));
    out.push(("editor-edit", edit_screen));
    let opened = ready(lib.open_pack_file(PackFileHandle::issue(1))).expect("review");
    let PackFileOpened::Ready(review) = opened else {
        panic!("the fake reviews a pack");
    };
    let mut review_screen = base.clone();
    review_screen.library = Some(LibraryScreen::Import(Box::new(ImportState::Review(review))));
    out.push(("import-review", review_screen));
    let mut problem = base.clone();
    problem.library = Some(LibraryScreen::Import(Box::new(ImportState::Problem(
        lib.key_problem(),
    ))));
    out.push(("import-problem", problem));
    let mut panel = base.clone();
    panel.step = PackStep::Match;
    panel.shape = Some(ready(api.shape_check(chosen, table)).expect("shape"));
    panel.save_panel = Some(SavePanel {
        open: true,
        basis: ready(lib.matching_basis(table)).expect("basis"),
        saved: Some(
            ready(lib.save_pack_matching(
                chosen,
                table,
                SaveMatching {
                    name: raw.to_owned(),
                },
            ))
            .expect("saved")
            .name,
        ),
    });
    out.push(("save-panel", panel));
    out
}

/// Names of the screens, in the order `pack_screens` returns them.
const PACK_SCREENS: [&str; 16] = [
    "pick",
    "fit",
    "file",
    "match",
    "check",
    "check-narrow",
    "send",
    "added",
    "running",
    "recovered",
    "key-prompt",
    "editor",
    "editor-edit",
    "import-review",
    "import-problem",
    "save-panel",
];

#[test]
fn every_pack_screen_is_drawn_from_the_hostile_fake_and_is_inert_for_the_corpus() {
    // The screens exist for every string and are the 16 of the list (no state silently skipped).
    for index in 0..XSS_CORPUS.len() {
        let names: Vec<&str> = pack_screens(index, false).iter().map(|(n, _)| *n).collect();
        assert_eq!(names, PACK_SCREENS, "string #{index}");
    }
    for (at, name) in PACK_SCREENS.iter().enumerate() {
        assert_raw_corpus_inert(&format!("hostile PackApi fake: {name}"), |raw| {
            mount_pack(pack_screens(index_of(raw), false).remove(at).1)
        });
    }
}

// ---- the positive control: the screens draw the seed --------------------------------------------

/// The tags put in front of the texts the fake does not seed itself (see `pack_screens`).
const TAG_PRINTER: &str = "Zp1 ";
const TAG_FILE: &str = "Zf1 ";
const TAG_KEY: &str = "Zk1 ";
const TAG_SIZE: &str = "Zs1 ";
const TAG_OPEN: &str = "Zo1 ";

#[derive(Props, Clone, PartialEq)]
struct Probe {
    text: String,
}

fn probe_text(p: Probe) -> Element {
    rsx! { span { "{p.text}" } }
}

fn probe_attr(p: Probe) -> Element {
    rsx! { input { value: "{p.text}" } }
}

/// How the page writes `text` in a text node and in an attribute value (asked of the renderer, so
/// the control checks the escaped form of every string, markup-leading ones included).
fn escaped_forms(text: &str) -> Vec<String> {
    let render = |component: fn(Probe) -> Element| {
        let mut dom = VirtualDom::new_with_props(
            component,
            Probe {
                text: text.to_owned(),
            },
        );
        dom.rebuild_in_place();
        dioxus_ssr::render(&dom)
    };
    let span = render(probe_text);
    let text_form = span
        .strip_prefix("<span>")
        .and_then(|s| s.strip_suffix("</span>"))
        .unwrap_or_else(|| panic!("an unexpected text node: {span}"))
        .to_owned();
    let input = render(probe_attr);
    let attr_form = input
        .split_once("value=\"")
        .and_then(|(_, rest)| rest.rsplit_once('"'))
        .map(|(value, _)| value.to_owned())
        .unwrap_or_else(|| panic!("an unexpected attribute: {input}"));
    vec![text_form, attr_form]
}

/// The first characters of `raw` as a screen holds them (cleaned), in the page's escaped forms.
fn seen_forms(tag: &str, raw: &str) -> Vec<String> {
    let seed = display_text(&format!("{tag}{raw}"), 120);
    let head: String = seed.as_str().chars().take(14).collect();
    assert!(!head.trim().is_empty(), "no visible text in {raw:?}");
    escaped_forms(&head)
}

/// For each screen, the tags of the texts it must show: "" is the text the fake seeds itself, the
/// others are the hand-seeded fields. Every other screen of the list shows none of the seeds, and
/// says why. A screen with a seeded field must show it for every string of the corpus.
const PACK_SHOWS: &[(&str, &[&str])] = &[
    ("pick", &[""]),
    ("fit", &[""]),
    ("file", &[TAG_FILE]),
    ("match", &["", TAG_PRINTER]),
    ("check", &[""]),
    ("check-narrow", &[""]),
    ("send", &[""]),
    ("added", &[]),
    ("running", &[""]),
    ("recovered", &[]),
    ("key-prompt", &[TAG_KEY]),
    ("editor", &[""]),
    ("editor-edit", &[""]),
    ("import-review", &[""]),
    ("import-problem", &[""]),
    ("save-panel", &[""]),
];

#[test]
fn the_hostile_pack_screens_show_every_seeded_text_escaped_for_every_string() {
    assert_eq!(PACK_SHOWS.len(), PACK_SCREENS.len());
    let mut checked = 0;
    for (index, raw) in XSS_CORPUS.iter().enumerate() {
        let screens = pack_screens(index, true);
        for ((name, screen), (listed, tags)) in screens.into_iter().zip(PACK_SHOWS) {
            assert_eq!(name, *listed);
            let mut dom = mount_pack(screen);
            dom.rebuild_in_place();
            let html = dioxus_ssr::render(&dom);
            for tag in *tags {
                let forms = seen_forms(tag, raw);
                assert!(
                    forms.iter().any(|f| html.contains(f.as_str())),
                    "#{index} {name}: the text {tag:?}{raw:?} is not on the screen as {forms:?}"
                );
                checked += 1;
            }
        }
    }
    let per_string: usize = PACK_SHOWS.iter().map(|(_, tags)| tags.len()).sum();
    assert_eq!(checked, per_string * XSS_CORPUS.len());
}

// ---- the queue drawer, drawn from FakeQueueApi::hostile ----------------------------------------

#[derive(Props, Clone, PartialEq)]
struct QueueCase {
    screen: QueueScreen,
}

fn queue_case(c: QueueCase) -> Element {
    rsx! { QueueSection { screen: c.screen, on_event: |_| {} } }
}

fn mount_queue(screen: QueueScreen) -> VirtualDom {
    VirtualDom::new_with_props(queue_case, QueueCase { screen })
}

fn queue_screen_of(fake: &FakeQueueApi) -> QueueScreen {
    let items = ready(fake.queue_list(0, PageRequest::new(100, 100))).expect("list");
    QueueScreen {
        view: QueueView {
            more: items.next.is_some(),
            items: items.items().to_vec(),
            groups: ready(fake.queue_groups()).expect("groups"),
            totals: ready(fake.queue_totals()).expect("totals"),
        },
        loaded: true,
        ..QueueScreen::default()
    }
}

/// Every state of the drawer's list, from the replies of the hostile fake `index`.
fn queue_screens(index: usize, marked: bool) -> Vec<(&'static str, QueueScreen)> {
    let raw = XSS_CORPUS[index];
    let tagged = |tag: &str| {
        if marked {
            format!("{tag}{raw}")
        } else {
            raw.to_owned()
        }
    };
    let mut out = Vec::new();
    let waiting = FakeQueueApi::hostile(index);
    out.push(("waiting", queue_screen_of(&waiting)));
    // Printing and done.
    let fake = FakeQueueApi::hostile(index);
    {
        let mut items = fake.items.borrow_mut();
        items[0].state = ItemStateView::Printing;
        items[0].shares[0].state = ItemStateView::Printing;
        items[2].state = ItemStateView::Done;
        items[2].shares[0].state = ItemStateView::Done;
    }
    refresh(&fake);
    out.push(("running", queue_screen_of(&fake)));
    // A printer stopped after a failed label.
    let fake = FakeQueueApi::hostile(index);
    fake.items.borrow_mut()[0].state = ItemStateView::Failed;
    fake.items.borrow_mut()[0].shares[0].state = ItemStateView::Failed;
    refresh(&fake);
    fake.groups.borrow_mut()[0].state = GroupStateView::AfterFailure;
    out.push(("group-failed", queue_screen_of(&fake)));
    // A printer waits for a roll: the size is text.
    let fake = FakeQueueApi::hostile(index);
    fake.groups.borrow_mut()[1].state = GroupStateView::MediaChange {
        item_number: 3,
        size: display_text(&tagged(TAG_SIZE), 40),
    };
    out.push(("roll-change", queue_screen_of(&fake)));
    // After a restart.
    let fake = FakeQueueApi::hostile(index);
    for item in fake.items.borrow_mut().iter_mut() {
        item.state = ItemStateView::Paused;
    }
    out.push(("after-restart", queue_screen_of(&fake)));
    // Items that need a key, and one that cannot be resumed.
    let fake = FakeQueueApi::hostile(index);
    {
        let mut items = fake.items.borrow_mut();
        items[0].secret_present = true;
        items[0].state = ItemStateView::NeedsKey;
        items[1].state = ItemStateView::NotResumable;
    }
    fake.groups.borrow_mut()[0].state = GroupStateView::NeedsKey { item_number: 1 };
    out.push(("secret-items", queue_screen_of(&fake)));
    // The queue is large; the other list prints; an item is opened.
    let mut large = queue_screen_of(&FakeQueueApi::hostile(index));
    large.view.totals.pending_prints = 5_000;
    out.push(("large", large));
    let mut gated = queue_screen_of(&FakeQueueApi::hostile(index));
    gated.labels_running = true;
    out.push(("other-list-printing", gated));
    let mut opened = queue_screen_of(&FakeQueueApi::hostile(index));
    opened.open = Some(OpenRun {
        item: opened.view.items[0].item,
        view: reyin_editor_core::screens::pack::send::PackRunView {
            title: display_text(&tagged(TAG_OPEN), 80),
            phase: PackRunPhase::Interrupted,
            total: 42,
            done: 10,
            failed: 1,
        },
    });
    out.push(("open-run", opened));
    let mut narrow = queue_screen_of(&FakeQueueApi::hostile(index));
    narrow.narrow = true;
    out.push(("narrow", narrow));
    out
}

fn refresh(fake: &FakeQueueApi) {
    let items = fake.items.borrow().clone();
    let mut groups = fake.groups.borrow_mut();
    for g in groups.iter_mut() {
        *g = group_of(g.printer.index(), g.name.as_str(), &items, g.state.clone());
    }
}

const QUEUE_SCREENS: [&str; 10] = [
    "waiting",
    "running",
    "group-failed",
    "roll-change",
    "after-restart",
    "secret-items",
    "large",
    "other-list-printing",
    "open-run",
    "narrow",
];

#[test]
fn every_drawer_state_is_drawn_from_the_hostile_fake_and_is_inert_for_the_corpus() {
    for index in 0..XSS_CORPUS.len() {
        let names: Vec<&str> = queue_screens(index, false)
            .iter()
            .map(|(n, _)| *n)
            .collect();
        assert_eq!(names, QUEUE_SCREENS, "string #{index}");
    }
    for (at, name) in QUEUE_SCREENS.iter().enumerate() {
        assert_raw_corpus_inert(&format!("hostile QueueApi fake: {name}"), |raw| {
            mount_queue(queue_screens(index_of(raw), false).remove(at).1)
        });
    }
}

/// For each drawer state, the tags of the texts it must show (see `PACK_SHOWS`).
const QUEUE_SHOWS: &[(&str, &[&str])] = &[
    ("waiting", &[""]),
    ("running", &[""]),
    ("group-failed", &[""]),
    ("roll-change", &["", TAG_SIZE]),
    ("after-restart", &[""]),
    ("secret-items", &[""]),
    ("large", &[""]),
    ("other-list-printing", &[""]),
    ("open-run", &["", TAG_OPEN]),
    ("narrow", &[""]),
];

#[test]
fn the_hostile_queue_screens_show_every_seeded_text_escaped_for_every_string() {
    assert_eq!(QUEUE_SHOWS.len(), QUEUE_SCREENS.len());
    let mut checked = 0;
    for (index, raw) in XSS_CORPUS.iter().enumerate() {
        let screens = queue_screens(index, true);
        for ((name, screen), (listed, tags)) in screens.into_iter().zip(QUEUE_SHOWS) {
            assert_eq!(name, *listed);
            let mut dom = mount_queue(screen);
            dom.rebuild_in_place();
            let html = dioxus_ssr::render(&dom);
            for tag in *tags {
                let forms = seen_forms(tag, raw);
                assert!(
                    forms.iter().any(|f| html.contains(f.as_str())),
                    "#{index} {name}: the text {tag:?}{raw:?} is not on the screen as {forms:?}"
                );
                checked += 1;
            }
        }
    }
    let per_string: usize = QUEUE_SHOWS.iter().map(|(_, tags)| tags.len()).sum();
    assert_eq!(checked, per_string * XSS_CORPUS.len());
}

/// The control can fail: a screen that stops drawing a seeded text is caught, markup-leading
/// strings included (the escaped form is what is looked for).
#[test]
fn the_positive_control_fails_when_a_screen_stops_drawing_the_text() {
    let raw = "<img src=x onerror=alert(1)>";
    let forms = seen_forms("", raw);
    assert!(forms.iter().all(|f| f.contains("&#60;img")), "{forms:?}");
    let drawn = "<span>&#60;img src=x onerror=alert(1)&#62;</span>";
    let not_drawn = "<span>an empty screen</span>";
    assert!(forms.iter().any(|f| drawn.contains(f.as_str())));
    assert!(!forms.iter().any(|f| not_drawn.contains(f.as_str())));
}

// ---- the three widths ------------------------------------------------------------------------

#[test]
fn each_state_of_the_pack_screen_and_the_drawer_has_the_layout_of_its_width() {
    // The widths of the acceptance: 1440 (wide), 1000 (medium), 390 (compact). The view-model rule
    // is `LayoutMode::narrow_screens`; the root class and the shape of the entries follow it.
    for (width, narrow) in [(1440.0, false), (1000.0, false), (390.0, true)] {
        assert_eq!(layout_mode(width, 100).narrow_screens(), narrow, "{width}");
        for index in [0, 5, XSS_CORPUS.len() - 1] {
            for (name, mut screen) in pack_screens(index, false) {
                screen.narrow = narrow;
                let mut dom = mount_pack(screen);
                dom.rebuild_in_place();
                let html = dioxus_ssr::render(&dom);
                assert_eq!(
                    html.contains("class=\"pk narrow\""),
                    narrow,
                    "{width} px, pack {name}"
                );
                // Entries: cards at 390 px, a table otherwise; never both.
                assert!(
                    !(html.contains("pk-entry-cards") && html.contains("pk-table")),
                    "{width} px, pack {name}"
                );
                if name == "check" || name == "check-narrow" {
                    assert_eq!(
                        html.contains("pk-entry-cards"),
                        narrow,
                        "{width} px, {name}"
                    );
                }
            }
            for (name, mut screen) in queue_screens(index, false) {
                screen.narrow = narrow;
                let mut dom = mount_queue(screen);
                dom.rebuild_in_place();
                let html = dioxus_ssr::render(&dom);
                assert_eq!(
                    html.contains("class=\"cq narrow\""),
                    narrow,
                    "{width} px, drawer {name}"
                );
            }
        }
    }
}

/// The defect this package found: the pack workspace never told its screen the window was narrow,
/// so the 390 px entry cards and state 13 were unreachable in a build. It now follows the window.
#[test]
fn the_pack_workspace_and_the_drawer_follow_the_window_width() {
    use super::pack::workspace::PackWorkspace;
    use super::queue::workspace::CoreQueueSection;
    use crate::host::{self, Host};
    use reyin_editor_core::screens::fakes::{FakeAutomationApi, FakeBatchApi};
    use std::rc::Rc;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("rt");
    for (width, narrow) in [(1440.0, false), (1000.0, false), (390.0, true)] {
        let pack = Rc::new(FakePackApi::new());
        host::install(Host {
            batch: Rc::new(FakeBatchApi::new()),
            automation: Rc::new(FakeAutomationApi::new()),
        });
        host::install_packs(host::PackHostApis {
            pack: pack.clone(),
            queue: pack,
            library: Rc::new(
                reyin_editor_core::screens::pack::fakes_library::FakePackLibraryApi::new(),
            ),
        });
        for drawer in [false, true] {
            let mut dom = if drawer {
                VirtualDom::new(CoreQueueSection)
            } else {
                VirtualDom::new(PackWorkspace)
            };
            dom.rebuild_in_place();
            dom.in_runtime(|| crate::layout::set_viewport_for_test(width));
            let html = rt.block_on(async {
                for _ in 0..6 {
                    let _ = tokio::time::timeout(
                        std::time::Duration::from_millis(200),
                        dom.wait_for_work(),
                    )
                    .await;
                    dom.render_immediate(&mut dioxus::dioxus_core::Mutations::default());
                }
                dioxus_ssr::render(&dom)
            });
            let class = if drawer { "cq narrow" } else { "pk narrow" };
            assert_eq!(
                html.contains(&format!("class=\"{class}\"")),
                narrow,
                "{width} px, drawer {drawer}: {html}"
            );
        }
        host::uninstall();
    }
}
