//! Tests of the pack flow on screen: one golden HTML per state of mockup P-31 this
//! build has, the XSS corpus through every text field, the keyboard paths and the workspace
//! against the fakes. Regenerate goldens with `REYIN_BLESS=1 cargo test -p reyin-editor-ui
//! --features native-api screens::pack`.

use super::workspace::PackWorkspace;
use super::{
    FileLoad, GROUP_LIST_ID, PACK_LIST_ID, PackEvent, PackScreen, PackView, ROOT_ID, Sent,
};
use crate::corpus_harness::assert_corpus_inert;
use crate::host::{self, Host};
use crate::inspector_tests::{element_id, form_event, install_test_converter, key_event};
use crate::screens::tests::golden;
use dioxus::dioxus_core::Mutations;
use dioxus::prelude::*;
use reyin_editor_core::screens::batch::data_step::{
    DataParts, DataSummary, FormatChoice, HeaderChoice, HeaderWhy, RowView,
};
use reyin_editor_core::screens::batch::preview_step::{
    DRAWING_NOTE, DrawingLoad, DrawingReason, PrinterView, RowText,
};
use reyin_editor_core::screens::fakes::{FakeAutomationApi, FakeBatchApi, fake_drawing};
use reyin_editor_core::screens::pack::api::{GroupRef, PackRef};
use reyin_editor_core::screens::pack::check::{
    CheckLoad, ENTRY_LAYOUT_NOTE, EntryRow, EntryStateView, GroupRow, GroupState, MemberTotal,
    PackBlockingView, PackLimit, PackNoticeView, PackSummary, PrinterTotal,
};
use reyin_editor_core::screens::pack::fakes::FakePackApi;
use reyin_editor_core::screens::pack::list::{FitBand, FitRow, PackRow, PackShape};
use reyin_editor_core::screens::pack::match_step::{
    MemberCard, MemberProblem, RoleView, ShapeCheck,
};
use reyin_editor_core::screens::pack::send::{PackRunPhase, PackRunView, RecoveredRun};
use reyin_editor_core::screens::pack::{PackState, PackStep};
use reyin_editor_core::screens::{DisplayText, PackPlanHandle, PrinterChoice, display_text};
use std::rc::Rc;

#[derive(Props, Clone, PartialEq)]
struct Case {
    screen: PackScreen,
}

fn case(c: Case) -> Element {
    rsx! { PackView { screen: c.screen, on_event: |_| {} } }
}

fn logging_case(c: Case) -> Element {
    let mut log = use_signal(String::new);
    rsx! {
        PackView {
            screen: c.screen,
            on_event: move |event: PackEvent| log.write().push_str(&format!("{event:?};")),
        }
        span { id: "log", "{log}" }
    }
}

fn render(screen: PackScreen) -> String {
    let mut dom = VirtualDom::new_with_props(case, Case { screen });
    dom.rebuild_in_place();
    dioxus_ssr::render(&dom)
}

fn mount(screen: PackScreen) -> VirtualDom {
    VirtualDom::new_with_props(case, Case { screen })
}

// ---- the states ---------------------------------------------------------------------------------------

fn pack_rows() -> Vec<PackRow> {
    vec![
        PackRow::new(
            PackRef::issue(1),
            "Order pack",
            Some("Shipping label, return address, a product label for each order line."),
            &["Shipping label", "Return address", "Product label"],
            PackShape::Grouped,
            Some("2026-11-20"),
        ),
        PackRow::new(
            PackRef::issue(2),
            "Gift pack",
            None,
            &["Gift label"],
            PackShape::Rows,
            None,
        ),
        PackRow::new(
            PackRef::issue(3),
            "Broken",
            None,
            &[],
            PackShape::Rows,
            None,
        )
        .unreadable(),
    ]
}

fn summary(labels: u64, prints: u64, invalid: u64) -> PackSummary {
    PackSummary {
        plan: PackPlanHandle::issue(1),
        pack_name: display_text("Order pack", 80),
        entries: labels + invalid + 1,
        labels,
        prints,
        invalid,
        skipped: 1,
        groups: 3,
        key_empty_rows: 0,
        members: vec![
            MemberTotal {
                member: display_text("Shipping label", 80),
                labels: 5,
                invalid,
                skipped: 0,
            },
            MemberTotal {
                member: display_text("Product label", 80),
                labels: labels.saturating_sub(5),
                invalid: 0,
                skipped: 1,
            },
        ],
        printers: vec![
            PrinterTotal {
                printer: display_text("Shipping printer", 80),
                labels: 5,
                prints: 5,
            },
            PrinterTotal {
                printer: display_text("Label printer", 80),
                labels: labels.saturating_sub(5),
                prints: prints.saturating_sub(5),
            },
        ],
        blocking: Vec::new(),
        notices: Vec::new(),
        has_counters: false,
        secret_present: false,
        key_prompt: None,
    }
}

fn entries() -> Vec<EntryRow> {
    vec![
        EntryRow {
            number: 1,
            member: display_text("Shipping label", 80),
            copies: 1,
            state: EntryStateView::Ready,
            texts: vec![
                RowText::new("Name", "Jane Example"),
                RowText::masked("Code"),
            ],
            source_rows: vec![1, 2],
        },
        EntryRow {
            number: 2,
            member: display_text("Return address", 80),
            copies: 0,
            state: EntryStateView::skipped("copies-zero"),
            texts: Vec::new(),
            source_rows: vec![2],
        },
        EntryRow {
            number: 3,
            member: display_text("Product label", 80),
            copies: 1,
            state: EntryStateView::invalid("pack-group-conflict"),
            texts: Vec::new(),
            source_rows: vec![3],
        },
    ]
}

fn groups() -> Vec<GroupRow> {
    vec![
        GroupRow::new(GroupRef::issue(1), 1, "Job 1", 3, GroupState::Ready),
        GroupRow::new(
            GroupRef::issue(2),
            2,
            "Job 2",
            2,
            GroupState::NeedsAttention,
        ),
        GroupRow::new(GroupRef::issue(3), 3, "Job 3", 1, GroupState::Blocked),
    ]
}

fn base() -> PackScreen {
    let mut s = PackScreen::new();
    s.packs = pack_rows();
    s.printers = vec![PrinterView::new(
        PrinterChoice::issue(0),
        "Warehouse printer",
    )];
    s
}

fn file_read() -> FileLoad {
    FileLoad::Read(Box::new(DataSummary::from_parts(DataParts {
        table: reyin_editor_core::screens::TableHandle::issue(1),
        file_name: "orders.csv",
        format: FormatChoice::Csv,
        encoding: None,
        delimiter: None,
        unsure: None,
        header: HeaderChoice::Present,
        header_why: HeaderWhy::Default,
        header_needs_confirmation: false,
        rows: 12,
        columns: vec!["Order", "Name"],
        size_bytes: 400,
        notes: Vec::new(),
        first_rows: vec![RowView::new(1, 2, &["1", "Jane"])],
    })))
}

fn checked(summary: PackSummary, step: PackStep) -> PackScreen {
    let mut s = base();
    s.step = step;
    s.chosen = Some(PackRef::issue(1));
    s.file = file_read();
    s.groups = groups();
    s.group = Some(GroupRef::issue(1));
    s.entries = entries();
    s.problems = entries().into_iter().skip(1).collect();
    s.load = CheckLoad::Ready(Box::new(summary));
    s
}

fn matched(shape: ShapeCheck, cards: Vec<MemberCard>) -> PackScreen {
    let mut s = base();
    s.step = PackStep::Match;
    s.chosen = Some(PackRef::issue(1));
    s.file = file_read();
    s.shape = Some(shape);
    s.cards = cards;
    s.roles = vec![
        RoleView::new(
            "Shipping printer",
            Some((PrinterChoice::issue(0), "Warehouse printer")),
            true,
        ),
        RoleView::new("Label printer", None, false),
    ];
    s
}

fn states() -> Vec<(PackState, PackScreen)> {
    let mut out = Vec::new();
    out.push((PackState::PickPack, base()));
    let mut s = base();
    s.chosen = Some(PackRef::issue(1));
    s.active_pack = Some(0);
    out.push((PackState::PackChosen, s));
    let mut s = base();
    s.step = PackStep::File;
    s.chosen = Some(PackRef::issue(1));
    out.push((PackState::DropFile, s));
    let mut s = base();
    s.step = PackStep::File;
    s.chosen = Some(PackRef::issue(1));
    s.file = file_read();
    out.push((PackState::FileRead, s));
    out.push((PackState::Match, matched(ShapeCheck::Fits, Vec::new())));
    out.push((
        PackState::Check,
        checked(summary(14, 17, 0), PackStep::Check),
    ));
    // 7: odd text in the file is shown as text.
    let mut s = checked(summary(14, 17, 0), PackStep::Check);
    s.entries[0].texts = vec![RowText::new(
        "Name",
        "<img src=x onerror=alert(1)> \u{202E}evil",
    )];
    out.push((PackState::OddText, s));
    let mut s = checked(summary(14, 17, 0), PackStep::Send);
    s.sent = Sent::Queued { created: true };
    out.push((PackState::Added, s));
    let mut s = base();
    s.fits = Some(Vec::new());
    out.push((PackState::NoFit, s));
    out.push((
        PackState::MissingColumn,
        matched(
            ShapeCheck::Fits,
            vec![MemberCard::new(
                "Product label",
                vec![MemberProblem::missing("Quantity")],
            )],
        ),
    ));
    out.push((
        PackState::Problems,
        checked(summary(10, 12, 2), PackStep::Check),
    ));
    let mut s = checked(summary(0, 0, 0), PackStep::Check);
    s.load = CheckLoad::Limit(PackLimit::Labels);
    out.push((PackState::TooLarge, s));
    out.push((
        PackState::Large,
        checked(summary(900, 1_500, 0), PackStep::Send),
    ));
    out.push((PackState::Empty, checked(summary(0, 0, 0), PackStep::Check)));
    let mut s = checked(summary(14, 17, 0), PackStep::Check);
    s.narrow = true;
    out.push((PackState::Narrow, s));
    out
}

/// Screens that have no number in the mockup: a close fit and the run after Print now.
fn extra_states() -> Vec<(&'static str, PackScreen)> {
    let mut close = base();
    let mut fit = FitRow::new(
        PackRef::issue(1),
        "Order pack",
        FitBand::Close,
        &["Return address"],
    );
    fit.ambiguous = true;
    close.fits = Some(vec![fit]);
    let mut running = checked(summary(14, 17, 0), PackStep::Send);
    running.sent = Sent::Running { created: true };
    running.run = Some(PackRunView {
        title: display_text("Order pack", 80),
        phase: PackRunPhase::Printing,
        total: 14,
        done: 3,
        failed: 0,
    });
    let mut blocked = checked(summary(14, 17, 0), PackStep::Check);
    blocked.load = match &blocked.load {
        CheckLoad::Ready(s) => {
            let mut s = (**s).clone();
            s.blocking = vec![PackBlockingView::from_slug(
                "driver_not_automation_safe",
                None,
            )];
            s.notices = vec![PackNoticeView::from_slug("template-changed")];
            CheckLoad::Ready(Box::new(s))
        }
        other => other.clone(),
    };
    let mut waiting = base();
    waiting.recovered = vec![
        RecoveredRun {
            run: reyin_editor_core::screens::PackRunRef::issue(1),
            view: PackRunView {
                title: display_text("Order pack", 80),
                phase: PackRunPhase::Paused,
                total: 14,
                done: 3,
                failed: 0,
            },
        },
        RecoveredRun {
            run: reyin_editor_core::screens::PackRunRef::issue(2),
            view: PackRunView {
                title: display_text("Gift pack", 80),
                phase: PackRunPhase::Interrupted,
                total: 6,
                done: 2,
                failed: 0,
            },
        },
    ];
    vec![
        ("pack-recovered-runs", waiting),
        ("pack-fit-close", close),
        ("pack-running", running),
        ("pack-check-findings", blocked),
        (
            "pack-send-invalid",
            checked(summary(10, 12, 2), PackStep::Send),
        ),
    ]
}

/// The check step with the first entry selected and this on show under the table.
fn with_entry_drawing(load: DrawingLoad) -> PackScreen {
    let mut s = checked(summary(14, 17, 0), PackStep::Check);
    s.entry = Some(1);
    s.drawing = load;
    s
}

fn entry_drawing_states() -> Vec<(&'static str, PackScreen)> {
    let mut narrow = with_entry_drawing(DrawingLoad::Drawn(fake_drawing()));
    narrow.narrow = true;
    let mut skipped = with_entry_drawing(DrawingLoad::Reason(DrawingReason::EntryNotPrinted));
    skipped.entry = Some(2);
    vec![
        (
            "pack-entry-drawing-drawn",
            with_entry_drawing(DrawingLoad::Drawn(fake_drawing())),
        ),
        (
            "pack-entry-drawing-asking",
            with_entry_drawing(DrawingLoad::Asking),
        ),
        ("pack-entry-drawing-not-printed", skipped),
        (
            "pack-entry-drawing-no-sample",
            with_entry_drawing(DrawingLoad::Reason(DrawingReason::NoSample)),
        ),
        (
            "pack-entry-drawing-too-large",
            with_entry_drawing(DrawingLoad::Reason(DrawingReason::TooLarge)),
        ),
        (
            "pack-entry-drawing-could-not",
            with_entry_drawing(DrawingLoad::Reason(DrawingReason::CouldNotDraw)),
        ),
        (
            "pack-entry-drawing-stuck",
            with_entry_drawing(DrawingLoad::Reason(DrawingReason::Busy)),
        ),
        ("pack-entry-drawing-narrow", narrow),
    ]
}

fn name_of(state: PackState, index: usize) -> String {
    format!("pack-{}-{index}", state.number().to_ascii_lowercase())
}

#[test]
fn pack_states_p31_each_have_a_component() {
    for (state, screen) in states() {
        let html = render(screen.clone());
        assert!(html.contains("id=\"pk-root\""), "{state:?}");
        // The screen is in the state the mockup numbers it by (state 7 is a check with odd text).
        // State 7 is a check like state 6, with odd text in the file.
        let seen = screen.state();
        assert!(
            seen == state || (state == PackState::OddText && seen == PackState::Check),
            "{state:?} {seen:?}"
        );
    }
    // Every state the view-model lists has a screen here.
    for state in PackState::ALL {
        assert!(states().iter().any(|(s, _)| *s == state), "{state:?}");
    }
}

#[test]
fn golden_pack_states() {
    for (i, (state, screen)) in states().into_iter().enumerate() {
        golden(&name_of(state, i), &render(screen));
    }
    for (name, screen) in extra_states() {
        golden(name, &render(screen));
    }
    for (name, screen) in entry_drawing_states() {
        golden(name, &render(screen));
    }
}

#[test]
fn the_selected_entry_is_drawn_under_the_note_and_says_it_is_a_layout() {
    let page = render(with_entry_drawing(DrawingLoad::Drawn(fake_drawing())));
    let img = page.find("<img").expect("the drawing");
    let note = page.find(DRAWING_NOTE).expect("the agreed sentence");
    let layout = page.find(ENTRY_LAYOUT_NOTE).expect("the layout sentence");
    assert!(
        note > img && layout > note,
        "the notes are under the picture"
    );
    // One picture, with the fixed alt text, whatever the entry holds.
    assert_eq!(page.matches("<img").count(), 1);
    for alt in page.split("alt=\"").skip(1) {
        assert_eq!(alt.split('"').next(), Some("Drawing of the selected label"));
    }
    // The selected entry is marked, in the table and for assistive technology.
    assert!(page.contains("aria-pressed=\"true\""), "{page}");
    let lower = page.to_lowercase();
    assert!(
        !lower.contains("shrink") && !lower.contains(" fits"),
        "{page}"
    );
}

#[test]
fn each_entry_is_chosen_with_a_button_in_the_table_and_in_the_cards() {
    for narrow in [false, true] {
        let mut screen = with_entry_drawing(DrawingLoad::None);
        screen.narrow = narrow;
        screen.entry = None;
        let page = render(screen);
        for number in 1..=3 {
            let id = format!("id=\"pk-entry-{number}\"");
            let at = page.find(&id).unwrap_or_else(|| panic!("{id} in {page}"));
            // A real button: Tab reaches it and Enter or Space press it.
            assert!(
                page[..at].ends_with("<button "),
                "{}",
                &page[at.saturating_sub(40)..at]
            );
        }
        assert!(!page.contains("aria-pressed=\"true\""));
    }
}

#[test]
fn every_other_state_of_the_entry_drawing_is_a_sentence_and_no_picture() {
    let none = render(with_entry_drawing(DrawingLoad::None));
    assert!(none.contains(reyin_editor_core::screens::pack::check::PICK_ENTRY_SENTENCE));
    for reason in DrawingReason::ALL {
        let page = render(with_entry_drawing(DrawingLoad::Reason(reason)));
        assert!(page.contains(reason.sentence()), "{page}");
        assert!(
            !page.contains("<img")
                && !page.contains(DRAWING_NOTE)
                && !page.contains(ENTRY_LAYOUT_NOTE),
            "{page}"
        );
    }
    let stuck = render(with_entry_drawing(DrawingLoad::Reason(DrawingReason::Busy)));
    assert!(stuck.contains("until the editor is restarted"), "{stuck}");
}

#[test]
fn what_each_state_says() {
    let all: Vec<String> = states()
        .into_iter()
        .map(|(_, s)| s)
        .chain(extra_states().into_iter().map(|(_, s)| s))
        .map(render)
        .collect();
    let all = all.join("\n");
    for text in [
        "Pick a pack",
        "None of your packs fits this file.",
        "This file has nothing for",
        "14 labels, 17 prints",
        "Select a label of the job to see it drawn.",
        "Skipped (",
        "Added to the queue",
        "I checked the printers and paper",
        "Print the valid ones",
        "Runs waiting for you",
        "Stop (the labels not yet printed are discarded)",
        "Remember these printers for this pack",
        "Nothing prints until you continue one.",
        "more than 50,000 labels",
        "Nothing in this file makes a label.",
        "Add to queue",
        "Print now",
        "The number of copies is 0, so it is left out.",
        "Rows of the same job disagree",
    ] {
        assert!(all.contains(text), "missing: {text}");
    }
}

#[test]
fn no_golden_claims_a_drawing_or_a_secret() {
    for (_, screen) in states() {
        let html = render(screen).to_lowercase();
        assert!(
            !html.contains("<img") && !html.contains("<canvas"),
            "{html}"
        );
        assert!(!html.contains("preview drawn"));
    }
}

#[test]
fn send_buttons_follow_the_same_rule() {
    // More than 1,000 prints: both are off until the box is ticked.
    let s = checked(summary(900, 1_500, 0), PackStep::Send);
    let html = render(s.clone());
    assert_eq!(html.matches("disabled=true").count(), 2, "{html}");
    let mut ticked = s;
    ticked.choices.checked_paper = true;
    assert_eq!(render(ticked).matches("disabled=true").count(), 0);
    // A plan with a problem needs "Print the valid ones".
    let s = checked(summary(10, 12, 2), PackStep::Send);
    assert_eq!(render(s.clone()).matches("disabled=true").count(), 2);
    let mut ok = s;
    ok.choices.valid_only = true;
    assert_eq!(render(ok).matches("disabled=true").count(), 0);
    // A secret and a blocking finding refuse, with their sentence.
    let mut secret = summary(3, 3, 0);
    secret.secret_present = true;
    let html = render(checked(secret, PackStep::Send));
    assert!(html.contains("Packs with secret values are not available here yet."));
    let mut blocked = summary(3, 3, 0);
    blocked.blocking = vec![PackBlockingView::from_slug(
        "driver_not_automation_safe",
        None,
    )];
    assert_eq!(
        render(checked(blocked, PackStep::Send))
            .matches("disabled=true")
            .count(),
        2
    );
}

#[test]
fn a_running_pack_shows_its_counts_and_actions() {
    let mut s = checked(summary(14, 17, 0), PackStep::Send);
    s.sent = Sent::Running { created: true };
    s.run = Some(PackRunView {
        title: display_text("Order pack", 80),
        phase: PackRunPhase::Printing,
        total: 14,
        done: 3,
        failed: 0,
    });
    let html = render(s);
    assert!(html.contains("3 of 14 printed") && html.contains("Pause") && html.contains("Stop"));
}

// ---- the corpus ---------------------------------------------------------------------------------------

#[test]
fn pack_text_fields_are_inert_for_the_corpus() {
    use reyin_editor_core::screens::pack::check::EntryStateView as S;
    let t = |text: &DisplayText| text.as_str().to_owned();
    assert_corpus_inert("PackRow.name", |x| {
        let mut s = base();
        s.packs[0].name = x;
        mount(s)
    });
    assert_corpus_inert("PackRow.description", |x| {
        let mut s = base();
        s.packs[0].description = Some(x);
        mount(s)
    });
    assert_corpus_inert("PackRow.members", |x| {
        let mut s = base();
        s.packs[0].members = vec![x];
        mount(s)
    });
    assert_corpus_inert("PackRow.last_used", |x| {
        let mut s = base();
        s.packs[0].last_used = Some(x);
        mount(s)
    });
    assert_corpus_inert("FitRow.name FitRow.missing_members", |x| {
        let mut s = base();
        let mut fit = FitRow::new(PackRef::issue(1), "p", FitBand::Close, &[]);
        fit.name = x.clone();
        fit.missing_members = vec![x];
        s.fits = Some(vec![fit]);
        mount(s)
    });
    assert_corpus_inert(
        "MemberCard.title MemberProblem.MissingColumn MemberProblem.LocaleRequired MemberProblem.TwoColumns",
        |x| {
            let mut card = MemberCard::new("m", Vec::new());
            card.title = x.clone();
            card.problems = vec![
                MemberProblem::MissingColumn(x.clone()),
                MemberProblem::LocaleRequired(x.clone()),
                MemberProblem::TwoColumns(x),
            ];
            mount(matched(ShapeCheck::Fits, vec![card]))
        },
    );
    assert_corpus_inert(
        "RoleView.role RoleView.printer_name PrinterView.name",
        |x| {
            let mut s = matched(ShapeCheck::Fits, Vec::new());
            s.roles[0].role = x.clone();
            s.roles[0].printer_name = Some(x.clone());
            s.printers[0].name = x;
            mount(s)
        },
    );
    assert_corpus_inert(
        "PackSummary.pack_name MemberTotal.member PrinterTotal.printer",
        |x| {
            let mut sum = summary(14, 17, 0);
            sum.pack_name = x.clone();
            sum.members[0].member = x.clone();
            sum.printers[0].printer = x;
            mount(checked(sum, PackStep::Check))
        },
    );
    assert_corpus_inert("GroupRow.key", |x| {
        let mut s = checked(summary(14, 17, 0), PackStep::Check);
        s.groups[0].key = x;
        mount(s)
    });
    assert_corpus_inert("EntryRow.member RowText.name RowText.value", |x| {
        let mut s = checked(summary(14, 17, 0), PackStep::Check);
        s.entries[0].member = x.clone();
        s.entries[0].texts = vec![RowText {
            name: x.clone(),
            value: x,
            masked: false,
        }];
        mount(s)
    });
    assert_corpus_inert("EntryRow.member RowText.value (narrow)", |x| {
        let mut s = checked(summary(14, 17, 0), PackStep::Check);
        s.narrow = true;
        s.entries[0].member = x.clone();
        s.entries[0].texts = vec![RowText {
            name: x.clone(),
            value: x,
            masked: false,
        }];
        mount(s)
    });
    assert_corpus_inert("EntryStateView.Skipped EntryStateView.Invalid", |x| {
        let mut s = checked(summary(14, 17, 2), PackStep::Check);
        s.problems = vec![
            EntryRow {
                state: S::Skipped(x.clone()),
                ..entries().remove(1)
            },
            EntryRow {
                state: S::Invalid(x),
                ..entries().remove(2)
            },
        ];
        mount(s)
    });
    assert_corpus_inert(
        "PackBlockingView.DriverNotReady PackBlockingView.Other PackNoticeView.Other",
        |x| {
            let mut sum = summary(14, 17, 0);
            sum.blocking = vec![
                PackBlockingView::DriverNotReady(Some(x.clone())),
                PackBlockingView::Other(x.clone()),
            ];
            sum.notices = vec![PackNoticeView::Other(x)];
            mount(checked(sum, PackStep::Check))
        },
    );
    assert_corpus_inert("PackRunView.title", |x| {
        let mut s = checked(summary(14, 17, 0), PackStep::Send);
        s.sent = Sent::Running { created: true };
        s.run = Some(PackRunView {
            title: x,
            phase: PackRunPhase::Printing,
            total: 2,
            done: 1,
            failed: 0,
        });
        mount(s)
    });
    assert_corpus_inert(
        "DataSummary.file_name DataSummary.columns (pack file step)",
        |x| {
            let mut s = base();
            s.step = PackStep::File;
            let FileLoad::Read(mut d) = file_read() else {
                unreachable!()
            };
            d.file_name = x.clone();
            d.columns = vec![x];
            s.file = FileLoad::Read(d);
            mount(s)
        },
    );
    let _ = t;
}

// ---- keyboard -----------------------------------------------------------------------------------------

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
fn arrows_enter_and_escape_in_the_pack_and_group_lists() {
    install_test_converter();
    let mut dom = VirtualDom::new_with_props(logging_case, Case { screen: base() });
    let edits = dom.rebuild_to_vec();
    let list = element_id(&edits, PACK_LIST_ID);
    press(&mut dom, list, Key::ArrowDown);
    press(&mut dom, list, Key::ArrowUp);
    press(&mut dom, list, Key::Enter);
    assert_eq!(log_of(&dom), "StepPack(1);StepPack(-1);Next;");
    let root = element_id(&edits, ROOT_ID);
    press(&mut dom, root, Key::Escape);
    assert!(log_of(&dom).ends_with("Back;"), "{}", log_of(&dom));
    // One tab stop for the list, options inside it.
    let page = dioxus_ssr::render(&dom);
    assert!(page.contains("role=\"listbox\"") && page.contains("tabindex=\"0\""));
    assert_eq!(page.matches("role=\"option\"").count(), 3);

    let mut dom = VirtualDom::new_with_props(
        logging_case,
        Case {
            screen: checked(summary(14, 17, 0), PackStep::Check),
        },
    );
    let edits = dom.rebuild_to_vec();
    let groups = element_id(&edits, GROUP_LIST_ID);
    press(&mut dom, groups, Key::ArrowDown);
    press(&mut dom, groups, Key::ArrowUp);
    assert_eq!(log_of(&dom), "StepGroup(1);StepGroup(-1);");
}

#[test]
fn tab_order_is_the_reading_order() {
    // No positive tabindex anywhere: the order is the order of the page.
    for (_, screen) in states() {
        let html = render(screen);
        assert!(!html.contains("tabindex=\"1\"") && !html.contains("tabindex=\"2\""));
    }
}

// ---- the workspace against the fakes -------------------------------------------------------------------

fn install_fakes() {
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
}

#[test]
fn the_workspace_lists_the_packs_of_the_host() {
    install_fakes();
    let mut dom = VirtualDom::new(PackWorkspace);
    dom.rebuild_in_place();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("rt");
    rt.block_on(async {
        for _ in 0..4 {
            dom.wait_for_work().await;
            dom.render_immediate(&mut Mutations::default());
            if dioxus_ssr::render(&dom).contains("Order pack") {
                break;
            }
        }
    });
    let html = dioxus_ssr::render(&dom);
    assert!(html.contains("Order pack") && html.contains("This pack file cannot be read"));
    host::uninstall();
}

#[test]
fn a_recovered_run_offers_continue_and_stop_and_an_interrupted_one_only_stop() {
    install_test_converter();
    let screen = extra_states().remove(0).1;
    let html = render(screen.clone());
    // The paused run has Continue and Stop; the interrupted one has Stop with its warning.
    assert_eq!(html.matches(">Continue<").count(), 1, "{html}");
    assert_eq!(html.matches(">Stop<").count(), 1);
    assert_eq!(
        html.matches("the labels not yet printed are discarded")
            .count(),
        1
    );
    let mut dom = VirtualDom::new_with_props(logging_case, Case { screen });
    dom.rebuild_in_place();
    let page = dioxus_ssr::render(&dom);
    assert!(page.contains("Continue"));
}

#[test]
fn remembering_printers_is_a_box_of_the_send_step_not_a_button_of_the_match_step() {
    let matched = render(matched(ShapeCheck::Fits, Vec::new()));
    assert!(!matched.contains("Remember these printers"), "{matched}");
    let sent = render(checked(summary(14, 17, 0), PackStep::Send));
    assert!(sent.contains("Remember these printers for this pack"));
    assert!(sent.contains("type=\"checkbox\""));
}

#[test]
fn an_interrupted_run_on_the_run_panel_says_what_stop_discards() {
    let mut s = checked(summary(14, 17, 0), PackStep::Send);
    s.sent = Sent::Running { created: true };
    s.run = Some(PackRunView {
        title: display_text("Order pack", 80),
        phase: PackRunPhase::Interrupted,
        total: 14,
        done: 3,
        failed: 0,
    });
    let html = render(s);
    assert!(
        html.contains("Stop discards the labels that have not printed"),
        "{html}"
    );
    assert!(html.contains("Stop (the labels not yet printed are discarded)"));
}

// ---- key packs ------------------------------------------------------------------------------

use super::prompt::{KEY_FIELD_ID, KeyBuffer};
use reyin_editor_core::screens::pack::key::{KeyPrompt, PromptState, SecretInput};

/// A canary that is not a key: nothing the page renders may hold it.
const CANARY: &str = "CANARY-5c1e90-NOT-A-REAL-KEY";

thread_local! {
    /// The buffer of the last `KeyCase`, so a test can look at it after events.
    static LAST_BUFFER: std::cell::RefCell<Option<KeyBuffer>> = const { std::cell::RefCell::new(None) };
}

#[derive(Props, Clone, PartialEq)]
struct KeyProps {
    screen: PackScreen,
    typed: Option<&'static str>,
}

/// The pack view with a buffer provided as the workspace provides it, optionally already typed in.
fn key_case(props: KeyProps) -> Element {
    let typed = props.typed;
    let signal = use_signal(move || {
        let mut key = SecretInput::new();
        if let Some(text) = typed {
            key.set(text.to_owned(), 0);
        }
        key
    });
    let buffer = KeyBuffer::new(signal, use_signal(|| 0_u32));
    use_context_provider(|| buffer);
    LAST_BUFFER.with(|last| *last.borrow_mut() = Some(buffer));
    rsx! { PackView { screen: props.screen, on_event: |_| {} } }
}

fn buffer_is_empty(dom: &VirtualDom) -> bool {
    dom.in_runtime(|| {
        LAST_BUFFER.with(|last| {
            last.borrow()
                .as_ref()
                .expect("a key case ran")
                .buffer
                .peek()
                .is_empty()
        })
    })
}

/// A runtime the key box's timer can run on (the desktop has one; a bare `VirtualDom` does not).
fn timer_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
}

fn render_key(screen: PackScreen, typed: Option<&'static str>) -> String {
    let rt = timer_runtime();
    let _guard = rt.enter();
    let mut dom = VirtualDom::new_with_props(key_case, KeyProps { screen, typed });
    dom.rebuild_in_place();
    dioxus_ssr::render(&dom)
}

fn key_summary() -> PackSummary {
    let mut s = summary(3, 3, 0);
    s.secret_present = true;
    s.key_prompt = Some(KeyPrompt::new("Private key", true));
    s
}

fn key_send(hint: PromptState) -> PackScreen {
    let mut s = checked(key_summary(), PackStep::Send);
    s.key_hint = hint;
    s
}

fn key_picker() -> PackScreen {
    let mut s = base();
    s.packs = vec![
        PackRow::new(
            PackRef::issue(1),
            "Key backup set",
            Some("Prints a private key backup, the matching public key and its fingerprint."),
            &["Private key backup", "Public key", "Fingerprint"],
            PackShape::One,
            None,
        )
        .builtin()
        .asking_for_key()
        .with_entry_form(),
        PackRow::new(
            PackRef::issue(2),
            "Key set from a list",
            None,
            &["SSH public key", "Fingerprint"],
            PackShape::Rows,
            None,
        )
        .builtin(),
        PackRow::new(
            PackRef::issue(3),
            "My key set",
            None,
            &["Private key backup"],
            PackShape::One,
            None,
        )
        .asking_for_key(),
    ];
    s.chosen = Some(PackRef::issue(1));
    s
}

/// The file step of the built-in key backup set: the entry form above the file chooser.
fn key_entry_form() -> PackScreen {
    let mut s = key_picker();
    s.chosen = Some(PackRef::issue(1));
    s.step = PackStep::File;
    s
}

fn key_states() -> Vec<(&'static str, PackScreen)> {
    vec![
        ("key-picker", key_picker()),
        ("key-check", checked(key_summary(), PackStep::Check)),
        ("key-send-empty", key_send(PromptState::Empty)),
        ("key-send-expired", key_send(PromptState::Expired)),
        ("key-send-refused", key_send(PromptState::Refused)),
        ("key-entry-form", key_entry_form()),
        ("key-check-narrow", {
            let mut s = checked(key_summary(), PackStep::Check);
            s.narrow = true;
            s
        }),
    ]
}

#[test]
fn golden_key_pack_states() {
    for (name, screen) in key_states() {
        let html = render_key(screen, None);
        assert!(!html.contains("CANARY"), "{name}");
        golden(name, &html);
    }
    // The key box with something typed in: the markup is the same as the empty one but for the
    // state line. The value is in no attribute and no text node.
    let filled = render_key(key_send(PromptState::Empty), Some(CANARY));
    assert!(!filled.contains("CANARY"), "{filled}");
    golden("key-send-filled", &filled);
}

#[test]
fn builtin_rows_show_the_mark_and_read_only_words_and_the_form_is_offered_to_one_pack() {
    let html = render_key(key_picker(), None);
    assert_eq!(html.matches(">Built in<").count(), 2, "{html}");
    assert_eq!(html.matches(">Asks for a key<").count(), 2);
    assert!(html.contains("Built in: it cannot be changed. Duplicate it to make your own."));
    // The built-in key backup set offers the form; the saved copy that asks for a key does not, and
    // says why; no page of the picker holds a form or a field.
    assert_eq!(
        html.matches("You can type the key&#39;s public details instead of choosing a file.")
            .count()
            + html
                .matches("You can type the key's public details instead of choosing a file.")
                .count(),
        1,
        "{html}"
    );
    assert_eq!(
        html.matches("Typing keys into the app works with the built-in Key backup set only.")
            .count(),
        1
    );
    assert!(!html.contains("<form") && !html.contains("pk-entry"));
    assert!(html.contains("Duplicate this pack"));
    // Edit and Delete do not exist on a built-in row (the saved row has its own buttons;
    // a built-in row has Export and says it is read only).
    for name in ["Key backup set", "Key set from a list"] {
        assert!(
            !html.contains(&format!("aria-label=\"Edit {name}\"")),
            "{name}"
        );
        assert!(
            !html.contains(&format!("aria-label=\"Delete {name}\"")),
            "{name}"
        );
        assert!(
            html.contains(&format!("aria-label=\"Export {name}\"")),
            "{name}"
        );
    }
    assert_eq!(
        html.matches("Read only: duplicate it to change a copy")
            .count(),
        2
    );
    assert!(html.contains("aria-label=\"Edit My key set\""));
}

#[test]
fn the_form_shows_only_for_a_chosen_pack_that_takes_it() {
    // Chosen pack 1 (the built-in set): the form. Pack 2 (the list pack) and pack 3 (a copy): none.
    let form = render_key(key_entry_form(), None);
    for id in [
        "pk-entry-key_name",
        "pk-entry-key_type",
        "pk-entry-fingerprint",
        "pk-entry-public_key",
    ] {
        assert!(form.contains(&format!("id=\"{id}\"")), "{id} in {form}");
    }
    for other in [2, 3] {
        let mut s = key_entry_form();
        s.chosen = Some(PackRef::issue(other));
        let html = render_key(s, None);
        assert!(!html.contains("pk-entry"), "pack {other} got the form");
    }
    // Nothing chosen: no form.
    let mut s = key_entry_form();
    s.chosen = None;
    assert!(!render_key(s, None).contains("pk-entry"));
    assert!(!key_entry_form().packs.is_empty() && key_entry_form().entry_form_open());
}

/// The opening tag of the first element of kind `tag` in `html`.
fn opening_tag<'a>(html: &'a str, tag: &str) -> &'a str {
    let start = html
        .find(&format!("<{tag} "))
        .unwrap_or_else(|| panic!("no <{tag}> in {html}"));
    let end = html[start..].find('>').expect("a tag end") + start;
    &html[start..=end]
}

#[test]
fn prompt_field_attributes() {
    for typed in [None, Some(CANARY)] {
        let html = render_key(key_send(PromptState::Empty), typed);
        let field = opening_tag(&html, "textarea");
        for needed in [
            "autocomplete=\"off\"",
            "spellcheck=\"false\"",
            "autocorrect=\"off\"",
            "autocapitalize=\"off\"",
            "class=\"pk-secret\"",
            &format!("id=\"{KEY_FIELD_ID}\""),
            "draggable=\"false\"",
        ] {
            assert!(field.contains(needed), "{needed} is missing from {field}");
        }
        // Masked by style, not by `type=password`; no `name` (no form store can key on it); no
        // `value`, so the markup never holds the key; no form element anywhere around it.
        for banned in ["type=\"password\"", " name=", " value=", "list="] {
            assert!(!field.contains(banned), "{banned} is in {field}");
        }
        assert!(!html.contains("<form"));
        assert!(!html.contains("CANARY"));
        // A one-line key gets an input with the same attributes.
        let mut one = key_send(PromptState::Empty);
        if let CheckLoad::Ready(s) = &mut one.load {
            s.key_prompt = Some(KeyPrompt::new("Passphrase", false));
        }
        let html = render_key(one, typed);
        let field = opening_tag(&html, "input id=\"pk-key-field\"");
        assert!(field.contains("autocomplete=\"off\"") && field.contains("spellcheck=\"false\""));
        assert!(!field.contains(" name=") && !field.contains(" value="));
    }
    // The masking rule is in the stylesheet, not in the type.
    let css = include_str!("../../styles/pack-key.css");
    assert!(css.contains("-webkit-text-security:disc"));
}

#[test]
fn prompt_field_no_copy_no_history() {
    install_test_converter();
    let rt = timer_runtime();
    let _guard = rt.enter();
    let mut dom = VirtualDom::new_with_props(
        key_case,
        KeyProps {
            screen: key_send(PromptState::Empty),
            typed: None,
        },
    );
    let edits = dom.rebuild_to_vec();
    let field = element_id(&edits, KEY_FIELD_ID);
    // The field listens for every way a key could be taken out of it, and for nothing that stores.
    let listened: Vec<String> = edits
        .edits
        .iter()
        .filter_map(|m| match m {
            dioxus::dioxus_core::Mutation::NewEventListener { name, id } if *id == field => {
                Some((*name).to_owned())
            }
            _ => None,
        })
        .collect();
    for needed in [
        "copy",
        "cut",
        "dragstart",
        "contextmenu",
        "input",
        "keydown",
    ] {
        assert!(
            listened.iter().any(|l| l == needed),
            "{needed} in {listened:?}"
        );
    }
    // Typing moves into the buffer; the page shows only the state line.
    dom.runtime()
        .handle_event("input", form_event(CANARY), field);
    dom.render_immediate(&mut Mutations::default());
    assert!(!buffer_is_empty(&dom));
    let html = dioxus_ssr::render(&dom);
    assert!(!html.contains("CANARY") && html.contains("The key is in memory only"));
    // The state line says the same for a short key and a long one: no length leaks.
    dom.runtime().handle_event("input", form_event("x"), field);
    dom.render_immediate(&mut Mutations::default());
    let short = dioxus_ssr::render(&dom);
    dom.runtime()
        .handle_event("input", form_event(&CANARY.repeat(40)), field);
    dom.render_immediate(&mut Mutations::default());
    assert_eq!(
        short,
        dioxus_ssr::render(&dom),
        "the page does not tell how long the key is"
    );
    // Escape wipes it (the screen's own Escape then closes the step) and replaces the element.
    dom.runtime()
        .handle_event("keydown", key_event(Key::Escape), field);
    let mut after = Mutations::default();
    dom.render_immediate(&mut after);
    assert!(buffer_is_empty(&dom));
    let field = element_id(&after, KEY_FIELD_ID);
    // A paste is the platform's: an input event, no handler of ours stops it.
    dom.runtime()
        .handle_event("input", form_event(CANARY), field);
    dom.render_immediate(&mut Mutations::default());
    assert!(!buffer_is_empty(&dom));
    drop(dom);
}

/// Mount the key box with a typed key, wipe it by `route`, and return the element ids of the field
/// before and after, and whether the buffer was empty.
fn field_ids_around_a_wipe(
    route: impl Fn(&mut VirtualDom, dioxus::dioxus_core::ElementId),
) -> (u32, u32) {
    install_test_converter();
    let rt = timer_runtime();
    let _guard = rt.enter();
    let mut dom = VirtualDom::new_with_props(
        key_case,
        KeyProps {
            screen: key_send(PromptState::Empty),
            typed: None,
        },
    );
    let edits = dom.rebuild_to_vec();
    let field = element_id(&edits, KEY_FIELD_ID);
    dom.runtime()
        .handle_event("input", form_event(CANARY), field);
    dom.render_immediate(&mut Mutations::default());
    assert!(!buffer_is_empty(&dom));
    route(&mut dom, field);
    assert!(buffer_is_empty(&dom));
    let mut after = Mutations::default();
    dom.render_immediate(&mut after);
    let renewed = element_id(&after, KEY_FIELD_ID);
    (field.0 as u32, renewed.0 as u32)
}

#[test]
fn a_wipe_replaces_the_field_element() {
    // The webview keeps typed text in the element, not in our buffer: every wipe must replace the
    // element (a new node with the field's id appears in the mutations), or the "cleared" key stays
    // readable by page script and comes back with the next keystroke.
    // Escape.
    let (old, new) = field_ids_around_a_wipe(|dom, field| {
        dom.runtime()
            .handle_event("keydown", key_event(Key::Escape), field);
    });
    assert_ne!(old, new, "Escape left the old field element in place");
    // Clear, expiry (both call `wipe`) and the send path (`take`).
    let (old, new) = field_ids_around_a_wipe(|dom, _| {
        dom.in_runtime(|| {
            LAST_BUFFER.with(|l| l.borrow().expect("buffer").wipe());
        });
    });
    assert_ne!(old, new, "wipe left the old field element in place");
    let (old, new) = field_ids_around_a_wipe(|dom, _| {
        dom.in_runtime(|| {
            let key = LAST_BUFFER.with(|l| l.borrow().expect("buffer").take());
            assert_eq!(key.expose_for_host(), CANARY);
        });
    });
    assert_ne!(old, new, "take left the old field element in place");
}

#[test]
fn the_buffer_is_never_wiped_without_replacing_the_field() {
    // No code path may clear the buffer behind `KeyBuffer`'s back (it would leave the typed text in
    // the element). Only `KeyBuffer::wipe` and the core's own `clear` may.
    for file in ["prompt.rs", "workspace.rs"] {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src/screens/pack")
            .join(file);
        let code = production(&std::fs::read_to_string(path).expect("source"));
        let direct =
            code.matches("write().clear()").count() + code.matches("buffer.clear()").count();
        let allowed = usize::from(file == "prompt.rs"); // the one inside `KeyBuffer::wipe`
        assert_eq!(
            direct, allowed,
            "{file} clears the buffer without replacing the field"
        );
        assert!(
            !code.contains("value:"),
            "{file} binds a value to the key field"
        );
    }
}

thread_local! {
    static SHOWN: std::cell::RefCell<Option<Signal<bool>>> = const { std::cell::RefCell::new(None) };
}

fn toggle_case() -> Element {
    let shown = use_signal(|| true);
    SHOWN.with(|s| *s.borrow_mut() = Some(shown));
    let signal = use_signal(|| {
        let mut key = SecretInput::new();
        key.set(CANARY.to_owned(), 0);
        key
    });
    let buffer = KeyBuffer::new(signal, use_signal(|| 0_u32));
    use_context_provider(|| buffer);
    LAST_BUFFER.with(|last| *last.borrow_mut() = Some(buffer));
    rsx! {
        if shown() {
            super::prompt::PromptField {
                prompt: KeyPrompt::new("Private key", true),
                hint: PromptState::Empty,
                on_expired: |()| {},
            }
        }
    }
}

#[test]
fn leaving_the_screen_wipes_the_key() {
    let rt = timer_runtime();
    let _guard = rt.enter();
    let mut dom = VirtualDom::new(toggle_case);
    dom.rebuild_in_place();
    assert!(
        !buffer_is_empty(&dom),
        "the key is in the box while it is shown"
    );
    // The screen moves on: the box unmounts, and the key goes with it.
    dom.in_runtime(|| {
        let mut shown = SHOWN.with(|s| s.borrow().expect("signal"));
        shown.set(false);
    });
    dom.render_immediate(&mut Mutations::default());
    assert!(buffer_is_empty(&dom), "the key outlived its box");
    assert!(!dioxus_ssr::render(&dom).contains(KEY_FIELD_ID));
}

#[test]
fn print_now_waits_for_the_key_and_the_queue_is_not_offered_for_a_key_pack() {
    let empty = render_key(key_send(PromptState::Empty), None);
    let print = empty.split("Print now").next().expect("a button");
    assert!(
        print
            .rsplit("<button")
            .next()
            .expect("tag")
            .contains("disabled")
    );
    assert!(empty.contains("Type or paste the key first."));
    let filled = render_key(key_send(PromptState::Empty), Some(CANARY));
    let print = filled.split("Print now").next().expect("a button");
    assert!(
        !print
            .rsplit("<button")
            .next()
            .expect("tag")
            .contains("disabled")
    );
    // Add to queue stays disabled with its sentence, key or not.
    let queue = filled.split("Add to queue").next().expect("button");
    assert!(
        queue
            .rsplit("<button")
            .next()
            .expect("tag")
            .contains("disabled")
    );
}

#[test]
fn key_guide_and_preview_note_are_on_the_send_step() {
    let html = render_key(key_send(PromptState::Empty), None);
    assert!(html.contains("Preview, not the key."));
    assert!(html.contains("Universal Clipboard"));
    assert!(html.contains("does not check that it belongs to the private key"));
    assert!(html.contains("does not work it out"));
    // No QR of the key and no drawing: the preview note is the only picture there is.
    assert!(!html.contains("<canvas") && !html.contains("<img") && !html.contains("data:image"));
}

#[test]
fn key_pack_text_fields_are_inert_for_the_corpus() {
    assert_corpus_inert("KeyPrompt.label", |x| {
        let mut s = key_send(PromptState::Empty);
        if let CheckLoad::Ready(summary) = &mut s.load {
            summary.key_prompt = Some(KeyPrompt {
                label: x,
                multiline: true,
            });
        }
        VirtualDom::new_with_props(
            key_case,
            KeyProps {
                screen: s,
                typed: None,
            },
        )
    });
}

// ---- scans: where a key may be, and what may touch the clipboard ----------------------------------------

fn sources(dir: &std::path::Path, out: &mut Vec<(String, String)>) {
    for entry in std::fs::read_dir(dir).expect("dir").flatten() {
        let path = entry.path();
        if path.is_dir() {
            sources(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs")
            && let Ok(text) = std::fs::read_to_string(&path)
        {
            out.push((path.to_string_lossy().replace('\\', "/"), text));
        }
    }
}

/// The byte offset just after the item that starts at `from` (after its attributes): the end of
/// its balanced braces, or its `;`. Strings, raw strings, char literals and comments are skipped,
/// so a brace in a literal does not count.
fn item_end(src: &str, from: usize) -> usize {
    let b = src.as_bytes();
    let mut i = from;
    let mut depth = 0_usize;
    while i < b.len() {
        match b[i] {
            b'/' if b.get(i + 1) == Some(&b'/') => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                let mut nest = 1;
                i += 2;
                while i < b.len() && nest > 0 {
                    if b[i] == b'/' && b.get(i + 1) == Some(&b'*') {
                        nest += 1;
                        i += 2;
                    } else if b[i] == b'*' && b.get(i + 1) == Some(&b'/') {
                        nest -= 1;
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
            }
            b'r' if matches!(b.get(i + 1), Some(b'"' | b'#'))
                && (i == 0 || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_')) =>
            {
                let mut j = i + 1;
                let mut hashes = 0;
                while b.get(j) == Some(&b'#') {
                    hashes += 1;
                    j += 1;
                }
                if b.get(j) == Some(&b'"') {
                    j += 1;
                    let close: Vec<u8> = std::iter::once(b'"')
                        .chain(std::iter::repeat_n(b'#', hashes))
                        .collect();
                    while j < b.len() && !b[j..].starts_with(&close) {
                        j += 1;
                    }
                    i = j + close.len();
                } else {
                    i += 1;
                }
            }
            b'"' => {
                i += 1;
                while i < b.len() && b[i] != b'"' {
                    i += if b[i] == b'\\' { 2 } else { 1 };
                }
                i += 1;
            }
            b'\'' => {
                // A char literal ('x', '\n', '\u{..}') or a lifetime ('a).
                let rest = &src[i + 1..];
                let lit = if rest.starts_with('\\') {
                    rest.find('\'').map(|n| n + 2)
                } else {
                    rest.chars().next().and_then(|c| {
                        (rest[c.len_utf8()..].starts_with('\'')).then_some(c.len_utf8() + 2)
                    })
                };
                i += lit.unwrap_or(1);
            }
            b'(' | b'[' | b'{' => {
                depth += 1;
                i += 1;
            }
            b')' | b']' => {
                depth = depth.saturating_sub(1);
                i += 1;
            }
            b'}' => {
                depth = depth.saturating_sub(1);
                i += 1;
                if depth == 0 {
                    return i;
                }
            }
            b';' if depth == 0 => return i + 1,
            _ => i += 1,
        }
    }
    b.len()
}

/// The text of `source` without its `#[cfg(test)]` items (a module, a function, a `use`, a
/// `const` ...) and without comment lines. Only the gated item is removed: everything after it is
/// still production code and is kept.
fn production(source: &str) -> String {
    let mut kept = String::new();
    let mut pos = 0;
    while let Some(found) = source[pos..].find("#[cfg(test)]") {
        let at = pos + found;
        let line_start = source[..at].rfind('\n').map_or(0, |n| n + 1);
        if !source[line_start..at].trim().is_empty() {
            // Not an attribute at the start of a line (inside text): keep it and go on.
            kept.push_str(&source[pos..at + 1]);
            pos = at + 1;
            continue;
        }
        kept.push_str(&source[pos..at]);
        pos = item_end(source, at + "#[cfg(test)]".len());
    }
    kept.push_str(&source[pos..]);
    kept.lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn production_removes_only_the_cfg_test_items_and_keeps_what_follows() {
    // The planted case of the scans: a production line after an early `#[cfg(test)]` item and
    // after a whole test module is still scanned; the gated items themselves are not.
    let src = "fn a() {}\n#[cfg(test)]\nuse std::fmt::{self, Debug};\n\
               fn b() { let _ = \"}\"; navigator.clipboard.writeText(k) }\n\
               #[cfg(test)]\n#[allow(dead_code)]\nmod tests { fn t() { let c = '}'; let s = r#\"}\"#; } }\n\
               fn c() { key.expose_for_host() }\n\
               #[cfg(test)]\nconst X: [u8; 2] = [1, 2];\n\
               fn d() { SecretText::from_prompt(x) }\n";
    let code = production(src);
    assert!(code.contains("navigator.clipboard"), "{code}");
    assert!(code.contains("expose_for_host"), "{code}");
    assert!(code.contains("SecretText"), "{code}");
    assert!(!code.contains("Debug"), "{code}");
    assert!(!code.contains("fn t()"), "{code}");
    assert!(!code.contains("[1, 2]"), "{code}");
    // Comments are dropped; text that only mentions the attribute is not a gate.
    assert!(!production("// the key\nfn f() {}").contains("the key"));
    assert!(production("let s = \"x #[cfg(test)] y\"; fn g() { z }").contains("fn g()"));
}

fn all_sources() -> Vec<(String, String)> {
    let here = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut out = Vec::new();
    sources(&here.join("src"), &mut out);
    sources(&here.join("../reyin-editor-core/src"), &mut out);
    out.into_iter()
        .filter(|(p, _)| {
            !p.ends_with("tests.rs") && !p.contains("_tests") && !p.contains("/tests/")
        })
        .collect()
}

#[test]
fn no_clipboard_write_of_secret() {
    // No file that can see a key (it names `SecretInput`, `KeyBuffer` or `PromptField`) writes to
    // the clipboard; and no production file of the crate writes to it at all.
    let writers = [
        "set_clipboard",
        "write_text(",
        "writeText",
        "clipboard().write",
        "ClipboardContext",
        "arboard",
        "execCommand('copy'",
        "execCommand('cut'",
        "execCommand(\"copy\"",
        "execCommand(\"cut\"",
        "navigator.clipboard",
        "copy_to_clipboard",
    ];
    for (path, text) in all_sources() {
        let code = production(&text);
        for w in writers {
            assert!(!code.contains(w), "{path} writes to the clipboard ({w})");
        }
        // `execCommand` is allowed for one thing: the system menu's Undo and Redo, passed to the
        // focused text field (found by the whole-file scan, which sees past an early `cfg(test)`).
        // It must never name a clipboard command, and the command must come from that one match.
        if code.contains("execCommand") {
            assert!(path.ends_with("src/menu_bar.rs"), "{path} uses execCommand");
            assert!(
                code.contains("if a == Action::Undo { \"undo\" } else { \"redo\" }"),
                "the menu's execCommand takes only undo or redo"
            );
            for bad in ["'paste'", "'copy'", "'cut'", "insertText"] {
                assert!(!code.contains(bad), "{path} names {bad}");
            }
        }
    }
    // The scan can fail: a planted writer is found.
    assert!(
        production("fn f() { navigator.clipboard.writeText(k) }").contains("navigator.clipboard")
    );
}

/// Whether a line names the buffer type at all: a field, a map or tuple of them, an `Option`, a
/// cell, a signal. A file that may not hold a key may not name the type.
fn holds_a_key(line: &str) -> bool {
    line.contains("SecretInput")
}

#[test]
fn the_field_scan_sees_map_tuple_and_wrapped_keys() {
    for planted in [
        "    keys: HashMap<String, SecretInput>,",
        "    pair: (u32, SecretInput),",
        "    list: Vec<SecretInput>,",
        "    held: Option<SecretInput>,",
        "    cell: RefCell<SecretInput>,",
        "    sig: Signal<SecretInput>,",
    ] {
        assert!(holds_a_key(planted), "{planted}");
    }
    assert!(!holds_a_key("    name: String,"));
}

#[test]
fn the_key_has_one_reader_and_no_home_in_state() {
    let mut readers = Vec::new();
    for (path, text) in all_sources() {
        let code = production(&text);
        if code.contains("expose_for_host") && !path.ends_with("screens/pack/key.rs") {
            readers.push(path.clone());
        }
        // No struct field, signal or option of a key anywhere but the one buffer of the workspace
        // and the box: a key in `PackScreen`, an event or a fake would be found here.
        for (n, line) in code.lines().enumerate() {
            let l = line.trim();
            let field = holds_a_key(l);
            let allowed = path.ends_with("screens/pack/key.rs")
                || path.ends_with("screens/pack/prompt.rs")
                || path.ends_with("screens/pack/workspace.rs")
                || path.ends_with("screens/pack/api.rs")
                || path.ends_with("pack/fakes.rs")
                || path.ends_with("host/pack.rs")
                || path.ends_with("host/origin.rs");
            if field && !allowed {
                panic!("{path}:{} holds a key: {l}", n + 1);
            }
        }
    }
    assert!(
        readers.len() == 1 && readers[0].ends_with("src/host/origin.rs"),
        "only the mint-point file reads a key: {readers:?}"
    );
    // No file keeps a key in a struct field except as a function argument: `PackHost`, the adapter
    // and the fakes take it by move and drop it.
    let host = all_sources()
        .into_iter()
        .find(|(p, _)| p.ends_with("host/pack.rs"))
        .expect("host/pack.rs")
        .1;
    let structs: Vec<&str> = host.split("struct ").skip(1).collect();
    for body in structs {
        let body = body.split("\n}").next().unwrap_or(body);
        assert!(
            !body.contains("SecretInput") && !body.contains("SecretText"),
            "a struct of the host holds a key: {body}"
        );
    }
}

#[test]
fn preview_plan_origin_has_one_caller() {
    // The person-origin used to show a key pack's plan is named by exactly one production call:
    // the plan call of `host/pack.rs`. The start and queue paths cannot reach it unseen.
    let mut callers = Vec::new();
    let mut defined = 0;
    for (path, text) in all_sources() {
        let code = production(&text);
        for line in code.lines() {
            if line.contains("preview_plan_origin") {
                if line.contains("fn preview_plan_origin") {
                    defined += 1;
                    assert!(path.ends_with("host/origin.rs"), "{path}");
                } else {
                    callers.push(path.clone());
                }
            }
        }
    }
    assert_eq!(defined, 1);
    assert_eq!(callers.len(), 1, "{callers:?}");
    assert!(callers[0].ends_with("host/pack.rs"), "{callers:?}");
    // The function that starts or queues never names it.
    let pack = all_sources()
        .into_iter()
        .find(|(p, _)| p.ends_with("host/pack.rs"))
        .expect("pack.rs")
        .1;
    let code = production(&pack);
    let at = code.find("preview_plan_origin").expect("call");
    let before = &code[..at];
    let fn_start = before.rfind("async fn ").expect("enclosing fn");
    let name = code[fn_start..].lines().next().unwrap_or("");
    assert!(
        name.starts_with("async fn plan_with("),
        "the caller must be the one plan call: {name}"
    );
}

/// What is wrong with the one-caller rule of `name`, a function of `owner` that only `caller` may
/// call, and only from the function that starts with `enclosing` (and, with `branch`, within
/// `window` characters after that text). The bare name counts wherever it stands in production code
/// (a call, a `use`, an alias, a reference), so the second mention in any file is a caller.
fn one_caller_problems(
    files: &[(String, String)],
    name: &str,
    owner: &str,
    caller: &str,
    enclosing: &str,
    branch: Option<(&str, usize)>,
) -> Vec<String> {
    let mut found = Vec::new();
    let mut defined = 0;
    let mut callers = Vec::new();
    for (path, text) in files {
        let code = production(text);
        for line in code.lines() {
            if !line.contains(name) {
                continue;
            }
            if line.contains(&format!("fn {name}")) {
                defined += 1;
                if !path.ends_with(owner) {
                    found.push(format!("{path} defines {name}"));
                }
            } else {
                callers.push(path.clone());
            }
        }
    }
    if defined != 1 {
        found.push(format!("{name} is defined {defined} times"));
    }
    if callers.len() != 1 || !callers.iter().all(|c| c.ends_with(caller)) {
        found.push(format!("{name} has callers {callers:?}"));
        return found;
    }
    let code = files
        .iter()
        .find(|(p, _)| p.ends_with(caller))
        .map(|(_, t)| production(t))
        .unwrap_or_default();
    let Some(at) = code.find(name) else {
        return found;
    };
    let before = &code[..at];
    let fn_start = before.rfind("fn ").unwrap_or(0);
    let head = code[fn_start..].lines().next().unwrap_or("");
    if !head.starts_with(enclosing) && !head.contains(enclosing) {
        found.push(format!("the call is in `{head}`, not in `{enclosing}`"));
    }
    if let Some((gate, window)) = branch
        && !before.rfind(gate).is_some_and(|i| at - i < window)
    {
        found.push(format!("the call is not under `{gate}`"));
    }
    found
}

#[test]
fn preview_entry_origin_has_one_caller() {
    // the same strength as `preview_plan_origin_has_one_caller`: one definition (the mint
    // point), one mention anywhere else (the plan call of the host, on the typed branch), and no
    // other function of that file.
    let files = all_sources();
    let problems = one_caller_problems(
        &files,
        "preview_entry_origin",
        "host/origin.rs",
        "host/pack.rs",
        "fn plan_with(",
        Some(("if work.typed {", 200)),
    );
    assert!(problems.is_empty(), "{problems:?}");
    // The scan can fail: every way around the rule is found.
    let origin = "pub(super) fn preview_entry_origin(p: &P) -> O { o }".to_owned();
    let call = "async fn plan_with() { let o = if work.typed { origin::preview_entry_origin(&p) } else { x }; }";
    let plant = |caller: &str, extra: Option<(&str, &str)>, branch: bool| {
        let mut f = vec![
            ("src/host/origin.rs".to_owned(), origin.clone()),
            ("src/host/pack.rs".to_owned(), caller.to_owned()),
        ];
        if let Some((path, text)) = extra {
            f.push((path.to_owned(), text.to_owned()));
        }
        one_caller_problems(
            &f,
            "preview_entry_origin",
            "host/origin.rs",
            "host/pack.rs",
            "fn plan_with(",
            branch.then_some(("if work.typed {", 200)),
        )
    };
    assert!(plant(call, None, true).is_empty());
    // A second caller in another file, a bare `use` and call in the same file, a call in another
    // function, and a call off the typed branch.
    assert!(
        !plant(
            call,
            Some(("src/screens/x.rs", "fn g() { preview_entry_origin(&p) }")),
            true
        )
        .is_empty()
    );
    let two = format!("use origin::preview_entry_origin;\n{call}");
    assert!(!plant(&two, None, true).is_empty());
    let other_fn = "fn start() { origin::preview_entry_origin(&p) }";
    assert!(!plant(other_fn, None, false).is_empty());
    let off = "async fn plan_with() { let o = origin::preview_entry_origin(&p); }";
    assert!(!plant(off, None, true).is_empty());
    // A second definition is found too.
    let mut f = files.clone();
    f.push((
        "src/host/x.rs".to_owned(),
        "pub fn preview_entry_origin() {}".to_owned(),
    ));
    assert!(
        !one_caller_problems(
            &f,
            "preview_entry_origin",
            "host/origin.rs",
            "host/pack.rs",
            "fn plan_with(",
            None
        )
        .is_empty()
    );
    // And the function is visible to the host module only, and checks the pack it is given.
    let src = production_of("host/origin.rs");
    assert!(
        src.contains("pub(super) fn preview_entry_origin(pack: &reyin::data::pack::LabelPack)")
    );
    assert!(!src.contains("pub fn preview_entry_origin"));
}

#[test]
fn the_secret_text_type_is_made_only_by_the_mint_point_file() {
    for (path, text) in all_sources() {
        let code = production(&text);
        if code.contains("SecretText") && !path.ends_with("host/origin.rs") {
            panic!("{path} names the engine's secret type");
        }
    }
}

#[test]
fn the_key_field_names_no_storage() {
    // The box and its guide never reach storage, history or the document model.
    let prompt = all_sources()
        .into_iter()
        .find(|(p, _)| p.ends_with("screens/pack/prompt.rs"))
        .expect("prompt.rs")
        .1;
    let code = production(&prompt);
    for banned in [
        "localStorage",
        "sessionStorage",
        "indexedDB",
        "storage::",
        "std::fs",
        "history",
        "autosave",
        concat!("ev", "al("),
        "document::",
        "tracing::",
        "println!",
        "eprintln!",
        "dbg!",
        "log::",
    ] {
        assert!(!code.contains(banned), "prompt.rs names {banned}");
    }
}

#[test]
fn prompt_packs_not_offered_on_web() {
    // Every pack screen, and with it the key box, is compiled only with `native-api`; the one
    // part of `screens` the web build draws is the shared print-queue list (D2, P4). The web
    // build's package graph has no host (the `web_graph` test). The core's key types hold no
    // element and no page code.
    let ui = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let screens = std::fs::read_to_string(ui.join("src/screens/mod.rs")).expect("screens/mod.rs");
    for module in [
        "pub(crate) mod pack;",
        "pub(crate) mod batch;",
        "pub(crate) mod automation;",
    ] {
        let at = screens.find(module).unwrap_or_else(|| panic!("{module}"));
        assert!(
            screens[..at]
                .trim_end()
                .ends_with("#[cfg(feature = \"native-api\")]"),
            "{module} must be native-only"
        );
    }
    let queue = screens
        .find("pub(crate) mod queue;")
        .expect("the shared queue module");
    assert!(
        !screens[..queue]
            .trim_end()
            .ends_with("#[cfg(feature = \"native-api\")]"),
        "the print-queue list is shared with the web build"
    );
    let core_key = all_sources()
        .into_iter()
        .find(|(p, _)| p.ends_with("pack/key.rs"))
        .expect("key.rs")
        .1;
    assert!(!core_key.contains("rsx!") && !core_key.contains("dioxus"));
}

/// The production code of the file `suffix` of either crate.
fn production_of(suffix: &str) -> String {
    let (_, text) = all_sources()
        .into_iter()
        .find(|(p, _)| p.ends_with(suffix))
        .unwrap_or_else(|| panic!("{suffix}"));
    production(&text)
}

/// The names of the entry form's path and the production files that may hold each. A
/// name that appears in any other production file is a way around the form's checks.
const ENTRY_NAMES: [(&str, &[&str]); 8] = [
    // The API calls and the screens that make them.
    (
        "plan_entered",
        &[
            "pack/api.rs",
            "pack/fakes.rs",
            "screens/pack/workspace.rs",
            "host/pack.rs",
        ],
    ),
    // The table of a typed plan is built in the exposure gate, from the form's fields.
    ("from_entered", &["host/exposure.rs", "host/pack.rs"]),
    // The typed origin and its proof: the mint file only.
    ("EditorTypedProof", &[]),
    ("editor_typed", &["host/origin.rs"]),
    ("start_pack_typed", &["host/origin.rs", "host/pack.rs"]),
    ("preview_entry_origin", &["host/origin.rs", "host/pack.rs"]),
    // The form's values leave the form in the table builder only.
    ("columns_for_host", &["pack/entry.rs", "host/exposure.rs"]),
    // The check of a field is the engine's one table, asked in the host only.
    ("looks_like_private_key", &["host/pack.rs"]),
];

#[test]
fn entry_form_exists_only_for_the_builtin_key_backup_set() {
    // The form is on, and it is a path with fixed sites. The behaviour (the host marks and
    // plans the built-in key backup set only) is `host::pack_tests::entry_form_is_for_the_builtin_*`.
    use reyin_editor_core::screens::pack::key::{
        ENTRY_FORM_AVAILABLE, ENTRY_FORM_BUILTIN_ONLY_SENTENCE,
    };
    const { assert!(ENTRY_FORM_AVAILABLE) };
    assert!(ENTRY_FORM_BUILTIN_ONLY_SENTENCE.contains("built-in Key backup set only"));
    for (path, text) in all_sources() {
        let found = entry_name_problems(&path, &production(&text));
        assert!(found.is_empty(), "{found:?}");
    }
    // The scan can fail: a planted name in a screen file, and a planted read of the switch, are found.
    assert!(!entry_name_problems("src/screens/x.rs", "fn f() { plan_entered(p, f) }").is_empty());
    assert!(
        !entry_name_problems("src/screens/x.rs", "let t = Table::from_entered(h, r);").is_empty()
    );
    assert!(!entry_name_problems("src/screens/x.rs", "if ENTRY_FORM_AVAILABLE {}").is_empty());
    assert!(entry_name_problems("src/host/pack.rs", "self.plan_entered(p, f)").is_empty());
}

/// What is wrong with the production `code` of the file `path`: a name of the form's path where it
/// may not be, or a read of the switch outside the three files that own it.
fn entry_name_problems(path: &str, code: &str) -> Vec<String> {
    let mut found = Vec::new();
    for (name, allowed) in ENTRY_NAMES {
        if code.contains(name) && !allowed.iter().any(|a| path.ends_with(a)) {
            found.push(format!("{path} names {name}: only {allowed:?} may"));
        }
    }
    if code.contains("ENTRY_FORM_AVAILABLE")
        && !["pack/key.rs", "screens/pack/mod.rs", "host/pack.rs"]
            .iter()
            .any(|a| path.ends_with(a))
    {
        found.push(format!("{path} reads the form's switch"));
    }
    found
}

#[test]
fn start_pack_typed_has_one_caller_and_the_typed_origin_two_sites() {
    // The note of the part 1 review: `start_pack_typed` takes any spec, and a table with no
    // provenance is the only mark of a typed one, so the one function that calls it must build the
    // spec from the plan the form made (`Inputs::spec`, whose table came from `from_entered`).
    let pack = production_of("host/pack.rs");
    assert_eq!(
        pack.matches("origin::start_pack_typed(").count(),
        1,
        "start_pack_typed has one caller"
    );
    let at = pack.find("origin::start_pack_typed(").expect("call");
    // The call is on the typed branch of the keyed attempt, which is for a held typed plan.
    let before = &pack[..at];
    assert!(
        before.rfind("if typed {").is_some_and(|i| at - i < 600),
        "the call is under `if typed`"
    );
    // `typed` is set from the held inputs, and those are typed only by the form's plan.
    assert_eq!(pack.matches("inputs.typed = typed;").count(), 1);
    assert_eq!(pack.matches("typed: false,").count(), 1);
    assert_eq!(pack.matches(".typed = true").count(), 0);
    assert!(pack.contains("self.plan_with(pack, table, true, templates, printers)"));
    // The table of that call is made from the form, not passed in.
    let plan_entered = pack
        .split("pub(super) async fn plan_entered(")
        .nth(1)
        .expect("fn");
    let body = plan_entered
        .split("async fn plan_with(")
        .next()
        .expect("body");
    assert!(body.contains("Guarded::from_entered(&form)"));
    assert!(!body.contains("self.data") && !body.contains("TableHandle"));
    // The other mint call, for the preview, is named once.
    let origin = production_of("host/origin.rs");
    assert_eq!(
        origin.matches(concat!(".typed_plan_", "origin()")).count(),
        2
    );
    assert_eq!(
        pack.matches("origin::preview_entry_origin(&work.pack)")
            .count(),
        1
    );
}

#[test]
fn the_entry_form_has_no_storage_clipboard_or_log() {
    let code = production_of("screens/pack/entry.rs");
    for banned in [
        "localStorage",
        "sessionStorage",
        "indexedDB",
        "storage::",
        "std::fs",
        "history",
        "autosave",
        concat!("ev", "al("),
        "document::",
        "tracing::",
        "println!",
        "eprintln!",
        "dbg!",
        "log::",
        "value:",
        "\"name\"",
        "type: \"password\"",
    ] {
        assert!(!code.contains(banned), "entry.rs names {banned}");
    }
    // It names no table, origin or engine type: the form only moves public text to the host.
    for banned in ["Table", "PlanOrigin", concat!("Local", "User"), "reyin::"] {
        assert!(!code.contains(banned), "entry.rs names {banned}");
    }
}

// ---- the entry form -------------------------------------------------------------------------

use super::entry::{EntryBuffer, field_id};
use reyin_editor_core::screens::pack::entry::{
    EntryDraft, EntryField, EntryFieldFlag, PRIVATE_KEY_IN_PUBLIC_FIELD_SENTENCE,
};

thread_local! {
    /// The draft of the last `entry_case`, so a test can look at it after events.
    static LAST_ENTRY: std::cell::RefCell<Option<EntryBuffer>> = const { std::cell::RefCell::new(None) };
    static ENTRY_SHOWN: std::cell::RefCell<Option<Signal<bool>>> = const { std::cell::RefCell::new(None) };
}

/// The file step of the built-in set with the draft provided as the workspace provides it, and a
/// log of the events the view reports.
fn entry_case() -> Element {
    let buffer = EntryBuffer::new(use_signal(EntryDraft::new), use_signal(|| [0_u32; 4]));
    use_context_provider(|| buffer);
    LAST_ENTRY.with(|last| *last.borrow_mut() = Some(buffer));
    let mut log = use_signal(String::new);
    rsx! {
        PackView {
            screen: key_entry_form(),
            on_event: move |event: PackEvent| log.write().push_str(&format!("{event:?};")),
        }
        span { id: "log", "{log}" }
    }
}

/// The form mounted under a switch, to unmount it.
fn entry_toggle_case() -> Element {
    let shown = use_signal(|| true);
    ENTRY_SHOWN.with(|s| *s.borrow_mut() = Some(shown));
    let buffer = EntryBuffer::new(use_signal(EntryDraft::new), use_signal(|| [0_u32; 4]));
    use_context_provider(|| buffer);
    LAST_ENTRY.with(|last| *last.borrow_mut() = Some(buffer));
    rsx! {
        if shown() {
            super::entry::EntryFormView { on_event: |_| {} }
        }
    }
}

fn entry_buffer() -> EntryBuffer {
    LAST_ENTRY.with(|l| l.borrow().expect("an entry case ran"))
}

fn type_into(dom: &mut VirtualDom, id: dioxus::dioxus_core::ElementId, text: &str) -> Mutations {
    dom.runtime().handle_event("input", form_event(text), id);
    let mut after = Mutations::default();
    dom.render_immediate(&mut after);
    after
}

/// Mount the entry form with a host that answers the live check (the fake's).
fn mounted_entry() -> (VirtualDom, Mutations) {
    install_test_converter();
    install_fakes();
    let mut dom = VirtualDom::new(entry_case);
    let edits = dom.rebuild_to_vec();
    (dom, edits)
}

fn log_text(dom: &VirtualDom) -> String {
    let html = dioxus_ssr::render(dom);
    html.split("id=\"log\">")
        .nth(1)
        .and_then(|r| r.split("</span>").next())
        .unwrap_or("")
        .to_owned()
}

#[test]
fn a_private_key_shape_is_not_kept_the_sentence_is_fixed_and_the_field_is_replaced() {
    let (mut dom, edits) = mounted_entry();
    let field = element_id(&edits, &field_id(EntryField::PublicKey));
    let secret =
        format!("-----BEGIN OPENSSH PRIVATE KEY-----\n{CANARY}\n-----END OPENSSH PRIVATE KEY-----");
    let after = type_into(&mut dom, field, &secret);
    let html = dioxus_ssr::render(&dom);
    // Said in the one fixed sentence; the text is nowhere in the page; the draft kept nothing.
    assert!(
        html.contains(PRIVATE_KEY_IN_PUBLIC_FIELD_SENTENCE),
        "{html}"
    );
    assert!(
        !html.contains("CANARY") && !html.contains("PRIVATE KEY-----"),
        "{html}"
    );
    let draft = entry_buffer().draft;
    assert_eq!(
        draft.peek().flag(EntryField::PublicKey),
        EntryFieldFlag::PrivateKeyShape
    );
    assert!(!draft.peek().filled(EntryField::PublicKey));
    assert!(draft.peek().form().is_none());
    assert!(!format!("{:?}", draft.peek()).contains("CANARY"));
    // The element that held the text was replaced by a new one.
    let renewed = element_id(&after, &field_id(EntryField::PublicKey));
    assert_ne!(field.0, renewed.0, "the old field element stayed in place");
    // A clean text takes the sentence away and is kept.
    type_into(
        &mut dom,
        renewed,
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIPUBLIC demo",
    );
    let html = dioxus_ssr::render(&dom);
    assert!(
        !html.contains(PRIVATE_KEY_IN_PUBLIC_FIELD_SENTENCE),
        "{html}"
    );
    assert!(draft.peek().filled(EntryField::PublicKey));
    host::uninstall();
}

#[test]
fn the_form_never_gives_a_typed_text_back_to_the_page() {
    // No `value` binding: the typed, clean text is in the draft and in no attribute or text node.
    let (mut dom, edits) = mounted_entry();
    let field = element_id(&edits, &field_id(EntryField::KeyName));
    type_into(&mut dom, field, CANARY);
    let html = dioxus_ssr::render(&dom);
    assert!(!html.contains("CANARY"), "{html}");
    assert!(entry_buffer().draft.peek().filled(EntryField::KeyName));
    let shown = format!("{:?}", entry_buffer().draft.peek());
    assert!(!shown.contains("CANARY"), "{shown}");
    host::uninstall();
}

#[test]
fn enter_checks_the_labels_only_when_every_field_is_filled_and_clear() {
    let (mut dom, edits) = mounted_entry();
    let ids: Vec<_> = EntryField::ALL
        .iter()
        .map(|f| element_id(&edits, &field_id(*f)))
        .collect();
    let enter = |dom: &mut VirtualDom, id| {
        dom.runtime()
            .handle_event("keydown", key_event(Key::Enter), id);
        dom.render_immediate(&mut Mutations::default());
    };
    for (i, field) in EntryField::ALL.iter().enumerate() {
        // Not complete yet: Enter reports nothing.
        enter(&mut dom, ids[0]);
        assert_eq!(log_text(&dom), "", "after {i} fields");
        type_into(&mut dom, ids[i], &format!("{} text", field.label()));
    }
    enter(&mut dom, ids[0]);
    assert_eq!(log_text(&dom), "PlanEntered;");
    // The event carries no text.
    assert!(!log_text(&dom).contains("text"));
    host::uninstall();
}

#[test]
fn every_wipe_of_the_form_replaces_every_field_element() {
    let (mut dom, edits) = mounted_entry();
    let before: Vec<_> = EntryField::ALL
        .iter()
        .map(|f| element_id(&edits, &field_id(*f)).0)
        .collect();
    let id = element_id(&edits, &field_id(EntryField::Fingerprint));
    type_into(&mut dom, id, "SHA256:demo");
    assert!(entry_buffer().draft.peek().filled(EntryField::Fingerprint));
    dom.in_runtime(|| entry_buffer().wipe());
    let mut after = Mutations::default();
    dom.render_immediate(&mut after);
    assert!(!entry_buffer().draft.peek().filled(EntryField::Fingerprint));
    for (i, field) in EntryField::ALL.iter().enumerate() {
        let renewed = element_id(&after, &field_id(*field)).0;
        assert_ne!(
            before[i], renewed,
            "{field:?} kept its element through a wipe"
        );
    }
    host::uninstall();
}

#[test]
fn leaving_the_form_wipes_what_was_typed() {
    install_test_converter();
    install_fakes();
    let mut dom = VirtualDom::new(entry_toggle_case);
    let edits = dom.rebuild_to_vec();
    let id = element_id(&edits, &field_id(EntryField::KeyName));
    type_into(&mut dom, id, "backup key");
    assert!(entry_buffer().draft.peek().filled(EntryField::KeyName));
    dom.in_runtime(|| {
        let mut shown = ENTRY_SHOWN.with(|s| s.borrow().expect("signal"));
        shown.set(false);
    });
    dom.render_immediate(&mut Mutations::default());
    assert!(!entry_buffer().draft.peek().filled(EntryField::KeyName));
    assert!(!dioxus_ssr::render(&dom).contains("pk-entry"));
    host::uninstall();
}

#[test]
fn the_entry_fields_are_plain_unnamed_fields_without_a_value() {
    let html = render_key(key_entry_form(), None);
    for field in EntryField::ALL {
        let tag = if field.multiline() {
            "textarea"
        } else {
            "input"
        };
        let start = html
            .find(&format!("<{tag} id=\"{}\"", field_id(field)))
            .or_else(|| {
                html.find(&format!("id=\"{}\"", field_id(field)))
                    .map(|at| html[..at].rfind('<').expect("tag start"))
            })
            .unwrap_or_else(|| panic!("{field:?} in {html}"));
        let end = html[start..].find('>').expect("tag end") + start;
        let opening = &html[start..=end];
        for needed in [
            "autocomplete=\"off\"",
            "spellcheck=\"false\"",
            "autocorrect=\"off\"",
            "autocapitalize=\"off\"",
        ] {
            assert!(opening.contains(needed), "{field:?}: {needed} in {opening}");
        }
        for banned in [" name=", " value=", "type=\"password\""] {
            assert!(
                !opening.contains(banned),
                "{field:?}: {banned} in {opening}"
            );
        }
    }
    assert!(!html.contains("<form"));
    // The private key is not here: no masked key box on the file step.
    assert!(!html.contains("pk-secret") && !html.contains(KEY_FIELD_ID));
}

#[test]
fn check_step_says_why_nothing_can_be_printed() {
    use super::ALL_INVALID_SENTENCE;
    // Every entry invalid: no label, no finding. The screen the person reaches says why, and
    // Continue is off (the send step, and so the host refusal, is not reachable from here).
    let html = render(checked(summary(0, 0, 4), PackStep::Check));
    assert!(html.contains(ALL_INVALID_SENTENCE), "{html}");
    assert!(!html.contains("Nothing in this file makes a label."));
    assert!(!html.contains("See the findings"));
    // An empty file keeps its own sentence, not the all-invalid one.
    let empty = render(checked(summary(0, 0, 0), PackStep::Check));
    assert!(empty.contains("Nothing in this file makes a label."));
    assert!(!empty.contains(ALL_INVALID_SENTENCE));
    // Labels that can print: neither sentence.
    let ok = render(checked(summary(3, 3, 1), PackStep::Check));
    assert!(!ok.contains(ALL_INVALID_SENTENCE));
}

#[test]
fn host_refusal_without_findings_does_not_point_at_findings() {
    // The host refuses ("blocked") but no finding is drawn: plain wording, no "above".
    let mut screen = checked(summary(3, 3, 0), PackStep::Send);
    screen.notice = Some(super::failure_sentence(Some("blocked")));
    let html = render(screen);
    assert!(
        html.contains("Reyin cannot send this plan. Nothing was sent."),
        "{html}"
    );
    assert!(!html.contains("See the findings"));
    // Same on the Check step when the summary carries no finding.
    let mut screen = checked(summary(3, 3, 0), PackStep::Check);
    screen.notice = Some(super::failure_sentence(Some("blocked")));
    let html = render(screen);
    assert!(
        html.contains("Reyin cannot send this plan. Nothing was sent."),
        "{html}"
    );
    assert!(!html.contains("See the findings"));
    // The send step's own reason for a blocking finding: findings are not drawn there.
    let mut blocked = summary(3, 3, 0);
    blocked.blocking = vec![PackBlockingView::from_slug(
        "driver_not_automation_safe",
        None,
    )];
    let html = render(checked(blocked, PackStep::Send));
    assert!(
        html.contains("Reyin cannot send this plan. Nothing was sent."),
        "{html}"
    );
    assert!(!html.contains("See the findings"));
}

#[test]
fn host_refusal_with_findings_points_at_them() {
    let mut blocked = summary(3, 3, 0);
    blocked.blocking = vec![PackBlockingView::from_slug(
        "driver_not_automation_safe",
        None,
    )];
    let mut screen = checked(blocked, PackStep::Check);
    screen.notice = Some(super::failure_sentence(Some("blocked")));
    let html = render(screen);
    assert!(
        html.contains("Reyin cannot send this plan. See the findings below."),
        "{html}"
    );
    assert!(!html.contains("Nothing was sent."));
}

#[test]
fn failed_check_with_blocked_code_does_not_point_at_findings() {
    let mut screen = checked(summary(3, 3, 0), PackStep::Check);
    screen.load = CheckLoad::Failed(Some("blocked"));
    let html = render(screen);
    assert!(
        html.contains("Reyin cannot send this plan. Nothing was sent."),
        "{html}"
    );
    assert!(!html.contains("See the findings"));
}

// ---- the library on screen --------------------------------------------------------

mod library_screens {
    use super::*;
    use crate::screens::pack::editor::{EDITOR_ID, EditorScreen};
    use crate::screens::pack::import_review::IMPORT_ID;
    use crate::screens::pack::library::{LibraryScreen, SavePanel};
    use reyin_editor_core::screens::pack::draft::{
        DraftShape, MemberLocks, PackDraft, TemplateChoice, TemplateChoiceRef, TemplatePick,
        TemplateVariableView, VariableWord, check_draft,
    };
    use reyin_editor_core::screens::pack::import::{
        ImportDone, ImportState, PackFileProblem, PackReview, PackReviewHandle, ReviewMember,
        ReviewRepeat, ReviewSecret,
    };
    use reyin_editor_core::screens::pack::library::{MatchingBasis, SaveTarget};

    fn choices() -> Vec<TemplateChoice> {
        vec![TemplateChoice::new(
            TemplateChoiceRef::issue(0),
            "Shipping label",
            "100 x 150 mm",
            vec![
                TemplateVariableView::new("name", VariableWord::Text),
                TemplateVariableView::new("token", VariableWord::Secret),
            ],
        )]
    }

    fn with_library(library: LibraryScreen) -> PackScreen {
        let mut s = base();
        s.library = Some(library);
        s
    }

    #[test]
    fn library_mode_refusal_notice_is_plain() {
        // Findings exist on the Check step, but the library covers it: nothing to point at.
        let (_, mut screen) = library_states().remove(0);
        let mut blocked = summary(3, 3, 0);
        blocked.blocking = vec![PackBlockingView::from_slug(
            "driver_not_automation_safe",
            None,
        )];
        let checked_screen = checked(blocked, PackStep::Check);
        screen.step = PackStep::Check;
        screen.load = checked_screen.load;
        screen.notice = Some(crate::screens::pack::failure_sentence(Some("blocked")));
        let html = render(screen);
        assert!(
            html.contains("Reyin cannot send this plan. Nothing was sent."),
            "{html}"
        );
        assert!(!html.contains("See the findings"));
    }

    fn rich_draft() -> PackDraft {
        let mut d = PackDraft::blank();
        d.name = "Order pack".to_owned();
        d.set_shape(DraftShape::Grouped);
        d.group_by.push(
            reyin_editor_core::screens::pack::draft::ColumnChoice::Header("Order".to_owned()),
        );
        d.members[0].title = "Shipping label".to_owned();
        d.members[0].template = TemplatePick::Choice(TemplateChoiceRef::issue(0));
        d.add_member();
        d.members[1].title = "Return address".to_owned();
        d.members[1].template = TemplatePick::Kept(display_text("Return label", 80));
        d.members[1].origin = Some(1);
        d.members[1].locks = MemberLocks {
            prompts: 1,
            locked_columns: 0,
        };
        d
    }

    fn review() -> PackReview {
        PackReview {
            review: PackReviewHandle::issue(1),
            file_name: display_text("orders.reyin-pack.json", 80),
            size_bytes: 2048,
            name: display_text("Order pack", 80),
            description: Some(display_text("Labels for an order", 300)),
            shape: PackShape::Grouped,
            group_columns: vec![display_text("Order", 80)],
            members: vec![
                ReviewMember::new(
                    "Shipping label",
                    ReviewRepeat::PerLine,
                    "user:1",
                    true,
                    "default",
                ),
                ReviewMember::new(
                    "Return address",
                    ReviewRepeat::Once,
                    "user:9",
                    false,
                    "returns",
                ),
            ],
            roles: vec![display_text("default", 40), display_text("returns", 40)],
            constants: 1,
            constant_keys: vec![display_text("postcode", 64)],
            key_prompts: 1,
            key_fields: vec![ReviewSecret::new("Shipping label", "api_key", "Key")],
            key_templates: vec![display_text("key:backup", 80)],
            has_signature: true,
            sha256: "0123456789abcdef".repeat(4),
            id_exists: true,
        }
    }

    /// Every library state, with a name.
    fn library_states() -> Vec<(&'static str, PackScreen)> {
        let mut new_pack = EditorScreen::new_pack(choices());
        let mut out = vec![(
            "editor-new",
            with_library(LibraryScreen::Editor(Box::new(new_pack.clone()))),
        )];
        new_pack.draft = rich_draft();
        new_pack.target = SaveTarget::Edit(PackRef::issue(1));
        new_pack.problems = check_draft(&PackDraft::blank(), &choices());
        out.push((
            "editor-edit",
            with_library(LibraryScreen::Editor(Box::new(new_pack))),
        ));
        for (name, state) in [
            ("import-idle", ImportState::Idle),
            ("import-reading", ImportState::Reading),
            ("import-review", ImportState::Review(Box::new(review()))),
            (
                "import-problem-large",
                ImportState::Problem(PackFileProblem::TooLarge),
            ),
            (
                "import-problem-key",
                ImportState::Problem(PackFileProblem::KeyMaterial(display_text(
                    "/members/0/title",
                    80,
                ))),
            ),
            (
                "import-done",
                ImportState::Done(Box::new(ImportDone {
                    name: display_text("Order pack", 80),
                    id: display_text("my-order-pack-2", 80),
                    sha256: "0123456789abcdef".repeat(4),
                    kept_both: true,
                })),
            ),
            ("import-declined", ImportState::Declined),
        ] {
            out.push((name, with_library(LibraryScreen::Import(Box::new(state)))));
        }
        // The save panel on the Match step, closed, open and saved (states 10).
        let panel = |open: bool, basis: MatchingBasis, saved: Option<&str>| {
            let mut s = matched(ShapeCheck::Fits, Vec::new());
            s.save_panel = Some(SavePanel {
                open,
                basis,
                saved: saved.map(|n| display_text(n, 80)),
            });
            s
        };
        out.push((
            "save-panel-closed",
            panel(false, MatchingBasis::ByHeader, None),
        ));
        out.push((
            "save-panel-open",
            panel(true, MatchingBasis::ByHeader, None),
        ));
        out.push((
            "save-panel-position",
            panel(true, MatchingBasis::ByPosition, None),
        ));
        out.push((
            "save-panel-saved",
            panel(false, MatchingBasis::ByHeader, Some("My order pack")),
        ));
        // The fit chip of state 11: a saved matching is recognised, and nothing is pre-selected.
        let mut s = base();
        s.fits = Some(vec![
            FitRow::new(PackRef::issue(1), "Order pack", FitBand::Close, &[]).recognised(),
        ]);
        out.push(("fit-recognised", s));
        // A list with a built-in pack: read only, Duplicate and Export only.
        let mut s = base();
        s.packs.insert(
            0,
            PackRow::new(
                PackRef::issue(9),
                "Key backup set",
                None,
                &["Key"],
                PackShape::One,
                None,
            )
            .builtin(),
        );
        out.push(("list-with-builtin", s));
        out
    }

    #[test]
    fn golden_pack_library_states() {
        for (name, screen) in library_states() {
            golden(&format!("pack-library-{name}"), &render(screen.clone()));
            let mut narrow = screen;
            narrow.narrow = true;
            golden(&format!("pack-library-{name}-narrow"), &render(narrow));
        }
    }

    #[test]
    fn library_states_show_the_words_of_the_mockup_and_the_limits() {
        let html = render(library_states().remove(0).1);
        for word in [
            "Create a pack",
            "What is the pack called?",
            "Which labels go together?",
            "How many labels",
            "Print it when",
            "Copies of each",
            "Does one order or group span several rows?",
            "Save the pack",
            "A pack has 1 to 16 labels.",
        ] {
            assert!(html.contains(word), "{word}");
        }
        // A secret field is never offered as something to fill.
        let edit = render(library_states().remove(1).1);
        assert!(
            edit.contains("asked at print time, never saved")
                || edit.contains("Asked at print time, never saved")
        );
        assert!(!edit.contains("<option value=\"token\""));
    }

    #[test]
    fn builtin_rows_offer_export_and_duplicate_only() {
        let html = render(
            library_states()
                .into_iter()
                .find(|(n, _)| *n == "list-with-builtin")
                .expect("state")
                .1,
        );
        assert!(html.contains("Read only: duplicate it to change a copy"));
        assert!(html.contains("aria-label=\"Export Key backup set\""));
        assert!(!html.contains("aria-label=\"Edit Key backup set\""));
        assert!(!html.contains("aria-label=\"Delete Key backup set\""));
        assert!(html.contains("aria-label=\"Edit Order pack\""));
        assert!(html.contains("aria-label=\"Delete Order pack\""));
        assert!(html.contains("New pack") && html.contains("Import a pack"));
    }

    #[test]
    fn escape_closes_the_editor_and_the_import_review() {
        install_test_converter();
        for id in [EDITOR_ID, IMPORT_ID] {
            let screen = library_states()
                .into_iter()
                .find(|(n, _)| {
                    (id == EDITOR_ID && *n == "editor-new")
                        || (id == IMPORT_ID && *n == "import-review")
                })
                .expect("state")
                .1;
            let mut dom = VirtualDom::new_with_props(logging_case, Case { screen });
            let edits = dom.rebuild_to_vec();
            let root = element_id(&edits, ROOT_ID);
            press(&mut dom, root, Key::Escape);
            assert_eq!(log_of(&dom), "Back;", "{id}");
        }
    }

    #[test]
    fn the_editor_and_the_review_are_real_buttons_in_reading_order() {
        for (name, screen) in library_states() {
            let html = render(screen);
            assert!(
                !html.contains("tabindex=\"1\"") && !html.contains("tabindex=\"2\""),
                "{name}"
            );
            // Every action is a button of type button (no form submits, no link).
            for part in html.split("<button").skip(1) {
                let tag = part.split('>').next().unwrap_or_default();
                assert!(tag.contains("type=\"button\""), "{name}: {tag}");
            }
            assert!(!html.contains("<a ") && !html.contains("href="), "{name}");
        }
        // Moving and removing a label are named buttons for each label.
        let html = render(library_states().remove(1).1);
        for label in ["Move label 2 up", "Remove label 1", "Move label 1 down"] {
            assert!(html.contains(label), "{label}");
        }
    }

    #[test]
    fn the_editor_and_the_review_follow_the_width() {
        let wide = render(library_states().remove(0).1);
        assert!(wide.contains("class=\"pk-editor\"") && !wide.contains("pk-editor narrow"));
        let mut narrow = library_states().remove(0).1;
        narrow.narrow = true;
        let html = render(narrow);
        assert!(html.contains("pk-editor narrow") && html.contains("class=\"pk narrow\""));
        let mut review_narrow = library_states()
            .into_iter()
            .find(|(n, _)| *n == "import-review")
            .expect("state")
            .1;
        review_narrow.narrow = true;
        assert!(render(review_narrow).contains("pk-import narrow"));
    }

    #[test]
    fn the_review_shows_the_digest_in_groups_of_eight_and_what_is_not_done() {
        let html = render(
            library_states()
                .into_iter()
                .find(|(n, _)| *n == "import-review")
                .expect("state")
                .1,
        );
        assert!(html.contains("01234567 89abcdef 01234567 89abcdef"));
        assert!(html.contains("Nothing is printed, and no printer or label design is bound."));
        assert!(html.contains("Not found: you choose one when you use it"));
        assert!(html.contains("Both are kept; nothing is replaced."));
    }

    #[test]
    fn the_save_panel_says_no_cell_is_saved_and_printers_are_not_kept() {
        let html = render(
            library_states()
                .into_iter()
                .find(|(n, _)| *n == "save-panel-open")
                .expect("state")
                .1,
        );
        assert!(html.contains("No cell of the file is saved."));
        assert!(html.contains("Printers are remembered only when you print"));
        let position = render(
            library_states()
                .into_iter()
                .find(|(n, _)| *n == "save-panel-position")
                .expect("state")
                .1,
        );
        assert!(position.contains("saved by position"));
    }

    #[test]
    fn pack_library_text_fields_are_inert_for_the_corpus() {
        use reyin_editor_core::screens::pack::draft::{
            ColumnChoice, DraftBinding, RuleChoice, RuleOp, RuleValue,
        };
        use reyin_editor_core::screens::pack::library::ColumnOption;
        // Label designs and their variables, with a binding and a rule that draw the variable keys.
        assert_corpus_inert(
            "TemplateChoice.name TemplateChoice.size TemplateVariableView.key",
            |x| {
                let mut c = choices();
                c[0].name = x.clone();
                c[0].size = x.clone();
                c[0].variables[0].key = x;
                let mut e = EditorScreen::new_pack(c);
                e.draft.members[0].template = TemplatePick::Choice(TemplateChoiceRef::issue(0));
                e.draft.members[0].bindings.push(DraftBinding {
                    variable: "name".to_owned(),
                    column: ColumnChoice::Position(0),
                    trim: false,
                });
                e.draft.members[0].rule = RuleChoice::Compare {
                    field: "name".to_owned(),
                    op: RuleOp::Equals,
                    value: RuleValue::Text("a".to_owned()),
                };
                mount(with_library(LibraryScreen::Editor(Box::new(e))))
            },
        );
        assert_corpus_inert("TemplatePick.Kept", |x| {
            let mut e = EditorScreen::new_pack(choices());
            e.draft.members[0].template = TemplatePick::Kept(x);
            mount(with_library(LibraryScreen::Editor(Box::new(e))))
        });
        assert_corpus_inert("ColumnOption.name", |x| {
            let mut e = EditorScreen::new_pack(choices());
            e.draft.set_shape(DraftShape::Grouped);
            e.columns = vec![ColumnOption {
                position: 0,
                name: x,
                first_row_may_be_data: false,
            }];
            mount(with_library(LibraryScreen::Editor(Box::new(e))))
        });
        assert_corpus_inert(
            "PackReview.file_name PackReview.name PackReview.description PackReview.group_columns PackReview.roles PackReview.constant_keys ReviewMember.title ReviewMember.template ReviewMember.role",
            |x| {
                let mut r = review();
                r.file_name = x.clone();
                r.name = x.clone();
                r.description = Some(x.clone());
                r.group_columns = vec![x.clone()];
                r.roles = vec![x.clone()];
                r.constant_keys = vec![x.clone()];
                r.members[0].title = x.clone();
                r.members[0].template = x.clone();
                r.members[0].role = x;
                mount(with_library(LibraryScreen::Import(Box::new(
                    ImportState::Review(Box::new(r)),
                ))))
            },
        );
        assert_corpus_inert("PackFileProblem.KeyMaterial", |x| {
            mount(with_library(LibraryScreen::Import(Box::new(
                ImportState::Problem(PackFileProblem::KeyMaterial(x)),
            ))))
        });
        assert_corpus_inert("ImportState.Done ImportDone.name ImportDone.id", |x| {
            mount(with_library(LibraryScreen::Import(Box::new(
                ImportState::Done(Box::new(ImportDone {
                    name: x.clone(),
                    id: x,
                    sha256: "0123456789abcdef".repeat(4),
                    kept_both: true,
                })),
            ))))
        });
        assert_corpus_inert(
            "ReviewSecret.label ReviewSecret.variable ReviewSecret.column PackReview.key_templates",
            |x| {
                let mut r = review();
                r.key_fields = vec![ReviewSecret {
                    label: x.clone(),
                    variable: x.clone(),
                    column: x.clone(),
                }];
                r.key_templates = vec![x];
                mount(with_library(LibraryScreen::Import(Box::new(
                    ImportState::Review(Box::new(r)),
                ))))
            },
        );
        assert_corpus_inert("SavedPack.name SavePanel.saved", |x| {
            let mut s = matched(ShapeCheck::Fits, Vec::new());
            s.save_panel = Some(SavePanel {
                open: false,
                basis: MatchingBasis::ByHeader,
                saved: Some(x),
            });
            mount(s)
        });
    }

    #[test]
    fn the_recognised_chip_is_a_chip_and_selects_nothing() {
        let html = render(
            library_states()
                .into_iter()
                .find(|(n, _)| *n == "fit-recognised")
                .expect("state")
                .1,
        );
        assert!(html.contains("Its columns look like the file it was saved with."));
        assert!(html.contains("Fits partly"));
        assert!(!html.contains("pk-card selected"));
    }
}
