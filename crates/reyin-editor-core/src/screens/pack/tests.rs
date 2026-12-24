//! Tests of the pack flow's view-model.

use super::check::*;
use super::fakes::FakePackApi;
use super::list::*;
use super::match_step::*;
use super::send::*;
use super::*;
use crate::screens::api::{PLAN_ROW_PAGE_CAP, PageRequest, TableHandle};
use crate::screens::corpus::XSS_CORPUS;

fn block<F: std::future::Future>(f: F) -> F::Output {
    let mut f = std::pin::pin!(f);
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    match f.as_mut().poll(&mut cx) {
        std::task::Poll::Ready(v) => v,
        std::task::Poll::Pending => panic!("a fake never waits"),
    }
}

fn summary(labels: u64, prints: u64, invalid: u64) -> PackSummary {
    let fake = FakePackApi::new();
    fake.set_counts(labels, prints, invalid);
    fake.summary.borrow().clone().expect("summary")
}

#[test]
fn pack_states_p31_each_have_a_view_model() {
    // Every state has a number and a step; the check states come from a summary.
    let numbers: Vec<_> = PackState::ALL.iter().map(|s| s.number()).collect();
    for n in [
        "1", "2", "3", "4", "5", "6", "7", "8", "E1", "E2", "E3", "E4", "E5", "E6", "13",
    ] {
        assert!(numbers.contains(&n), "state {n}");
    }
    // Not built, on purpose: 9 (drawer), 10, 11, 12.
    for n in ["9", "10", "11", "12"] {
        assert!(!numbers.contains(&n), "state {n} is not this package's");
    }
    assert_eq!(PackState::of_check(&summary(14, 17, 0)), PackState::Check);
    assert_eq!(
        PackState::of_check(&summary(14, 17, 2)),
        PackState::Problems
    );
    assert_eq!(PackState::of_check(&summary(0, 0, 0)), PackState::Empty);
    assert_eq!(
        PackState::of_check(&summary(900, 1_500, 0)),
        PackState::Large
    );
    assert_eq!(summary(14, 17, 0).counts_line(), "14 labels, 17 prints");
    assert_eq!(summary(1, 1, 0).counts_line(), "1 label, 1 print");
}

#[test]
fn close_fit_preselects_nothing() {
    let a = PackRef::issue(1);
    let b = PackRef::issue(2);
    assert_eq!(
        preselect(&[FitRow::new(a, "A", FitBand::Strong, &[])]),
        Some(a)
    );
    assert_eq!(preselect(&[FitRow::new(a, "A", FitBand::Close, &[])]), None);
    // A strong fit with a missing member, an ambiguous one, and two strong ones: nothing.
    assert_eq!(
        preselect(&[FitRow::new(a, "A", FitBand::Strong, &["M"])]),
        None
    );
    let mut amb = FitRow::new(a, "A", FitBand::Strong, &[]);
    amb.ambiguous = true;
    assert_eq!(preselect(&[amb]), None);
    assert_eq!(
        preselect(&[
            FitRow::new(a, "A", FitBand::Strong, &[]),
            FitRow::new(b, "B", FitBand::Strong, &[])
        ]),
        None
    );
    assert_eq!(preselect(&[]), None);
}

#[test]
fn shape_mismatch_blocks_continue_with_the_sentence() {
    let bad = ShapeCheck::Mismatch {
        needs: PackShape::One,
        rows: 2,
    };
    assert!(!bad.can_continue());
    assert_eq!(
        bad.sentence().as_deref(),
        Some("This pack needs a file with one row. This file has 2 rows.")
    );
    let roles = [RoleView::new(
        "r",
        Some((crate::screens::api::PrinterChoice::issue(0), "p")),
        false,
    )];
    assert!(!can_continue(&bad, &[], &roles));
    assert!(can_continue(&ShapeCheck::Fits, &[], &roles));
    // A missing printer or a problem also stops it.
    assert!(!can_continue(
        &ShapeCheck::Fits,
        &[],
        &[RoleView::new("r", None, false)]
    ));
    let card = MemberCard::new("m", vec![MemberProblem::TemplateNotFound]);
    assert!(!can_continue(&ShapeCheck::Fits, &[card], &roles));
}

#[test]
fn skipped_reasons_have_fixed_sentences_unknown_is_generic() {
    for code in KNOWN_SKIPPED {
        assert_ne!(skipped_sentence(code), GENERIC_SKIPPED, "{code}");
    }
    for code in KNOWN_INVALID {
        assert_ne!(invalid_sentence(code), GENERIC_INVALID, "{code}");
    }
    assert_eq!(skipped_sentence("<script>"), GENERIC_SKIPPED);
    assert_eq!(invalid_sentence("who-knows"), GENERIC_INVALID);
    // The code is never part of the sentence.
    for hostile in XSS_CORPUS {
        let s = EntryStateView::skipped(hostile)
            .sentence()
            .expect("sentence");
        assert_eq!(s, GENERIC_SKIPPED);
        assert!(!s.contains('<'));
    }
}

#[test]
fn invalid_entries_need_print_the_valid_ones() {
    let s = summary(10, 10, 2);
    assert_eq!(
        can_send(&s, SendChoices::default()),
        Err(SendBlock::InvalidNotAccepted)
    );
    let ok = can_send(
        &s,
        SendChoices {
            valid_only: true,
            checked_paper: false,
            ..Default::default()
        },
    )
    .expect("sends");
    assert!(ok.accept_invalid);
    // Without invalid entries the flag is never set, even if the box was ticked.
    let clean = summary(10, 10, 0);
    let ok = can_send(
        &clean,
        SendChoices {
            valid_only: true,
            checked_paper: false,
            ..Default::default()
        },
    )
    .expect("sends");
    assert!(!ok.accept_invalid);
}

#[test]
fn large_pack_needs_the_checkbox_over_1000_prints_for_print_and_queue() {
    // One rule serves both buttons: `can_send` takes no kind.
    for (prints, needs) in [(1_000, false), (1_001, true)] {
        let s = summary(500, prints, 0);
        let none = can_send(&s, SendChoices::default());
        assert_eq!(none.is_err(), needs, "{prints}");
        if needs {
            assert_eq!(none, Err(SendBlock::LargeNotChecked));
            assert!(
                can_send(
                    &s,
                    SendChoices {
                        valid_only: false,
                        checked_paper: true,
                        ..Default::default()
                    }
                )
                .is_ok()
            );
        }
    }
    assert_eq!(SendKind::PrintNow.button(), "Print now");
    assert_eq!(SendKind::AddToQueue.button(), "Add to queue");
}

#[test]
fn pack_pages_never_exceed_100() {
    let fake = FakePackApi::new();
    let rows: Vec<_> = (0..250)
        .map(|n| PackRow::new(PackRef::issue(n), "p", None, &[], PackShape::Rows, None))
        .collect();
    *fake.packs.borrow_mut() = rows;
    let page = block(fake.list_packs(0, PageRequest::new(10_000, PACK_PAGE))).expect("page");
    assert!(page.items().len() <= 100);
    assert_eq!(PACK_PAGE, PLAN_ROW_PAGE_CAP);
    let entries: Vec<_> = (0..250)
        .map(|n| EntryRow {
            number: n,
            member: crate::screens::display_text("m", 10),
            copies: 1,
            state: EntryStateView::Ready,
            texts: Vec::new(),
            source_rows: Vec::new(),
        })
        .collect();
    *fake.entries.borrow_mut() = entries;
    let page = block(fake.pack_entries(
        PackPlanHandle::issue(1),
        GroupRef::issue(1),
        0,
        PageRequest::plan_rows(5_000),
    ))
    .expect("page");
    assert_eq!(page.items().len(), 100);
}

#[test]
fn pack_with_prompts_or_secret_is_refused_with_one_sentence() {
    let mut s = summary(3, 3, 0);
    assert_eq!(pack_needs_secret(&s), None);
    s.secret_present = true;
    assert_eq!(pack_needs_secret(&s), Some(SECRET_REFUSED_SENTENCE));
    assert_eq!(can_send(&s, SendChoices::default()), Err(SendBlock::Secret));
    assert_eq!(SendBlock::Secret.sentence(), SECRET_REFUSED_SENTENCE);
}

#[test]
fn the_entry_drawing_sentences_are_plain_and_claim_no_fit() {
    assert_eq!(
        PICK_ENTRY_SENTENCE,
        "Select a label of the job to see it drawn."
    );
    assert!(ENTRY_LAYOUT_NOTE.contains("layout drawing"));
    assert!(ENTRY_LAYOUT_NOTE.contains("outlines"));
    // A drawing may leave out what prints on a condition, and says the sample may be incomplete.
    assert!(ENTRY_LAYOUT_NOTE.contains("on a condition may be left out"));
    assert!(ENTRY_LAYOUT_NOTE.contains("sample may be incomplete"));
    for text in [PICK_ENTRY_SENTENCE, ENTRY_LAYOUT_NOTE, COUNTERS_SENTENCE] {
        let l = text.to_lowercase();
        assert!(!l.contains("fits") && !l.contains("shrink") && !l.contains("looks like"));
    }
}

#[test]
fn an_entry_drawing_is_a_picture_or_a_fixed_reason() {
    use super::fakes::PackCall;
    use crate::screens::batch::preview_step::{DrawingAnswer, DrawingReason};
    let fake = FakePackApi::new();
    let plan = PackPlanHandle::issue(1);
    let entries = fake.entries.borrow().clone();
    let ready = entries
        .iter()
        .find(|e| e.state == EntryStateView::Ready)
        .expect("a ready entry");
    let other = entries.iter().find(|e| e.state != EntryStateView::Ready);
    match block(fake.entry_drawing(plan, ready.number, 7)).expect("answers") {
        DrawingAnswer::Drawn(d) => assert!(!d.png.is_empty()),
        other => panic!("{other:?}"),
    }
    if let Some(other) = other {
        assert_eq!(
            block(fake.entry_drawing(plan, other.number, 8)).expect("answers"),
            DrawingAnswer::Reason(DrawingReason::EntryNotPrinted)
        );
    }
    assert!(block(fake.entry_drawing(plan, 9_999, 9)).is_err());
    assert!(
        fake.log
            .borrow()
            .contains(&PackCall::EntryDrawing(ready.number, 7))
    );
    // A read: it is not a mutation, so it is on no list of mutations.
    assert!(
        !super::api::UNCONFIRMED_PACK_CALLS
            .iter()
            .any(|(call, _)| call.contains("drawing"))
    );
}

#[test]
fn limits_have_sentences() {
    let mut seen = std::collections::HashSet::new();
    for limit in PackLimit::ALL {
        assert!(seen.insert(limit.sentence()), "one sentence each");
        assert_eq!(PackLimit::of_code(limit.code()), Some(limit));
        assert!(limit.sentence().ends_with('.'));
    }
    assert_eq!(PackLimit::of_code("unknown"), None);
    assert!(PackLimit::Rows.sentence().contains("10,000"));
    assert!(PackLimit::Labels.sentence().contains("50,000"));
    assert!(PackLimit::Prints.sentence().contains("100,000"));
}

#[test]
fn the_flow_holds_handles_and_a_new_file_drops_the_plan() {
    let mut flow = PackFlow::default();
    assert!(!flow.can_enter(PackStep::Send));
    flow.choose_pack(PackRef::issue(1));
    flow.set_table(TableHandle::issue(1));
    assert!(flow.can_enter(PackStep::Match));
    flow.set_plan(PackPlanHandle::issue(1));
    assert!(flow.can_enter(PackStep::Send));
    flow.set_table(TableHandle::issue(2));
    assert_eq!(flow.plan(), None);
    flow.clear();
    assert_eq!(flow.pack(), None);
}

#[test]
fn run_actions_follow_the_phase() {
    let mut v = FakePackApi::new().run.borrow().clone();
    assert_eq!(
        v.actions(),
        vec![PackRunAction::Pause, PackRunAction::Cancel]
    );
    v.phase = PackRunPhase::Paused;
    assert_eq!(
        v.actions(),
        vec![PackRunAction::Resume, PackRunAction::Cancel]
    );
    // After an interruption a label may have printed: going on is offered, and says so.
    v.phase = PackRunPhase::Interrupted;
    assert_eq!(
        v.actions(),
        vec![PackRunAction::Resume, PackRunAction::Cancel]
    );
    assert!(v.phase.sentence().contains("some may come out twice"));
    // A label that cannot be sent again is never promised.
    v.phase = PackRunPhase::PausedInDoubt;
    assert_eq!(
        v.actions(),
        vec![PackRunAction::Resume, PackRunAction::Cancel]
    );
    assert!(v.phase.sentence().contains("does not send it again"));
    v.phase = PackRunPhase::TooLate;
    assert_eq!(v.actions(), vec![PackRunAction::Cancel]);
    assert!(!v.phase.ended() && v.phase.in_doubt());
    // A part waited more than 24 hours with no label in doubt: what can still go out is offered,
    // and nothing claims that a label may have printed.
    v.phase = PackRunPhase::PartExpired;
    assert_eq!(
        v.actions(),
        vec![PackRunAction::Resume, PackRunAction::Cancel]
    );
    v.phase = PackRunPhase::Expired;
    assert_eq!(v.actions(), vec![PackRunAction::Cancel]);
    for phase in [PackRunPhase::PartExpired, PackRunPhase::Expired] {
        let sentence = phase.sentence();
        assert!(!phase.ended() && !phase.in_doubt(), "{phase:?}");
        assert!(sentence.contains("24 hours"), "{sentence}");
        assert!(!sentence.contains("may or may not"), "{sentence}");
    }
    v.phase = PackRunPhase::DoneWithFailures;
    assert_eq!(v.actions(), vec![PackRunAction::RetryFailed]);
    v.phase = PackRunPhase::Done;
    assert!(v.actions().is_empty() && v.phase.ended());
}

#[test]
fn stop_on_an_interrupted_run_says_what_is_discarded() {
    assert!(
        PackRunPhase::Interrupted
            .sentence()
            .contains("Stopping discards the labels that have not printed")
    );
    assert!(STOP_DISCARDS_SENTENCE.contains("discards"));
    // Remembering printers is an option of a confirmed send, never a call of its own.
    let s = summary(3, 3, 0);
    let on = can_send(
        &s,
        SendChoices {
            remember: true,
            ..Default::default()
        },
    )
    .expect("sends");
    assert!(on.remember_printers && !on.accept_invalid);
    assert!(
        !can_send(&s, SendChoices::default())
            .expect("sends")
            .remember_printers
    );
    assert!(
        !super::api::UNCONFIRMED_PACK_CALLS
            .iter()
            .any(|(call, _)| call.contains("remember"))
    );
}

#[test]
fn a_pack_with_one_prompt_asks_for_the_key_and_is_not_refused() {
    use super::key::{KeyPrompt, SecretInput};
    use super::send::{SendKind, key_gate};
    let mut s = summary(3, 3, 0);
    s.secret_present = true;
    s.key_prompt = Some(KeyPrompt::new("Private key", true));
    assert_eq!(pack_needs_secret(&s), None, "the prompt carries it");
    assert!(super::check::asks_for_key(&s).is_some());
    assert!(can_send(&s, SendChoices::default()).is_ok());
    // Print now needs the key typed; the queue is not offered while the queue has no prompt.
    assert_eq!(
        key_gate(&s, false, SendKind::PrintNow),
        Err(SendBlock::KeyMissing)
    );
    assert_eq!(key_gate(&s, true, SendKind::PrintNow), Ok(()));
    assert_eq!(
        key_gate(&s, true, SendKind::AddToQueue),
        Err(SendBlock::KeyNotQueued)
    );
    // A pack without a prompt is not touched by the gate.
    assert_eq!(
        key_gate(&summary(1, 1, 0), false, SendKind::PrintNow),
        Ok(())
    );
    let _ = SecretInput::new();
}

#[test]
fn the_fake_records_that_a_key_came_and_nothing_of_it() {
    use super::fakes::{FakePackApi, PackCall};
    use super::key::SecretInput;
    use super::send::SendOptions;
    const CANARY: &str = "CANARY-77d2e1-NOT-A-REAL-KEY";
    let fake = FakePackApi::new();
    let mut key = SecretInput::new();
    key.set(CANARY.to_owned(), 0);
    block(fake.start_pack_with_key(PackPlanHandle::issue(1), SendOptions::default(), key))
        .expect("starts");
    let log = format!("{:?}", fake.log.borrow());
    assert!(!log.contains("CANARY") && !log.contains(&CANARY.len().to_string()));
    assert!(matches!(
        fake.log.borrow()[0],
        PackCall::StartWithKey { had_key: true, .. }
    ));
}

#[test]
fn duplicate_of_builtin_gets_a_saved_row_of_its_own() {
    use super::fakes::FakePackApi;
    let fake = FakePackApi::new();
    let before = fake.packs.borrow().len();
    let copy = block(fake.duplicate_pack(PackRef::issue(1), "My key set")).expect("copy");
    assert_eq!(fake.packs.borrow().len(), before + 1);
    let row = fake
        .packs
        .borrow()
        .iter()
        .find(|r| r.pack == copy)
        .cloned()
        .expect("row");
    assert!(row.badge.editable());
}

#[test]
fn an_entered_plan_has_no_table_and_a_file_takes_it_back() {
    use super::PackFlow;
    use crate::screens::api::TableHandle;
    let mut flow = PackFlow::default();
    flow.choose_pack(PackRef::issue(1));
    assert!(!flow.can_enter(PackStep::Check));
    flow.set_entered();
    assert!(flow.entered() && flow.table().is_none());
    // The check step can be entered from an entered plan; the match step cannot (no table).
    assert!(flow.can_enter(PackStep::Check) && !flow.can_enter(PackStep::Match));
    flow.set_plan(PackPlanHandle::issue(3));
    assert!(flow.can_enter(PackStep::Send));
    // A file read afterwards gives the typed plan up, and so does another pack.
    flow.set_table(TableHandle::issue(1));
    assert!(!flow.entered() && flow.plan().is_none() && flow.table().is_some());
    flow.set_entered();
    flow.set_plan(PackPlanHandle::issue(4));
    flow.choose_pack(PackRef::issue(2));
    assert!(!flow.entered() && flow.plan().is_none());
}

#[test]
fn the_entry_calls_are_listed_and_the_fake_never_keeps_a_form() {
    use super::entry::{EntryField, EntryFieldFlag, EntryForm};
    use super::fakes::PackCall;
    assert!(
        super::api::UNCONFIRMED_PACK_CALLS
            .iter()
            .any(|(call, _)| *call == "plan_entered")
    );
    let fake = FakePackApi::new();
    let form = EntryForm::new("CANARY-1-NOT-A-KEY", "t", "f", "p");
    let summary = block(fake.plan_entered(PackRef::issue(1), form)).expect("plans");
    let seen = format!("{:?} {:?}", fake.log.borrow(), summary);
    assert!(!seen.contains("CANARY"));
    assert_eq!(
        *fake.log.borrow(),
        vec![PackCall::PlanEntered(PackRef::issue(1))]
    );
    assert_eq!(
        fake.entry_check_field(EntryField::PublicKey, "-----BEGIN OPENSSH PRIVATE KEY-----"),
        EntryFieldFlag::PrivateKeyShape
    );
    assert_eq!(
        fake.entry_check_field(EntryField::PublicKey, "ssh-ed25519 AAAA"),
        EntryFieldFlag::Clear
    );
}

// ---- the library calls ------------------------------------------------------------

#[test]
fn unconfirmed_pack_calls_list_is_exact() {
    let calls: Vec<&str> = super::api::UNCONFIRMED_PACK_CALLS
        .iter()
        .map(|(call, _)| *call)
        .collect();
    for needed in [
        "open_pack_file",
        "check_pack_draft",
        "save_pack",
        "save_pack_matching",
        "export_pack",
        "duplicate_pack",
    ] {
        assert!(calls.contains(&needed), "{needed}");
    }
    // The two confirmed by a window are not on it, and nobody is listed twice.
    for confirmed in ["approve_pack_import", "delete_pack", "start_pack"] {
        assert!(!calls.contains(&confirmed), "{confirmed}");
    }
    let mut sorted = calls.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(sorted.len(), calls.len());
    assert!(
        super::api::UNCONFIRMED_PACK_CALLS
            .iter()
            .all(|(_, what)| !what.is_empty())
    );
}

#[test]
fn recognised_close_fit_preselects_nothing() {
    let id = PackRef::issue(1);
    let mut close = FitRow::new(id, "Orders", FitBand::Close, &[]).recognised();
    assert!(close.recognised);
    assert_eq!(preselect(std::slice::from_ref(&close)), None);
    close.band = FitBand::Strong;
    assert_eq!(
        preselect(&[close]),
        Some(id),
        "a single strong fit still does"
    );
    assert!(RECOGNISED_SENTENCE.contains("columns"));
}

#[test]
fn builtin_pack_is_read_only_and_offers_duplicate() {
    use super::fakes_library::FakePackLibraryApi;
    use super::library::{CODE_BUILTIN_READ_ONLY, PackLibraryApi, SaveTarget};
    let badge = key::BuiltinBadge::BuiltIn;
    assert!(!badge.editable() && badge.duplicable());
    let fake = FakePackLibraryApi::new();
    let builtin = PackRef::issue(2);
    let error = block(fake.open_pack_for_edit(builtin)).expect_err("read only");
    assert_eq!(error.code, Some(CODE_BUILTIN_READ_ONLY));
    let error = block(fake.delete_pack(builtin)).expect_err("read only");
    assert_eq!(error.code, Some(CODE_BUILTIN_READ_ONLY));
    let error = block(fake.save_pack(draft::PackDraft::blank(), SaveTarget::Edit(builtin)))
        .expect_err("read only");
    assert_eq!(error.code, Some(CODE_BUILTIN_READ_ONLY));
}

#[test]
fn pack_with_prompts_opens_with_key_parts_locked() {
    use super::fakes_library::FakePackLibraryApi;
    use super::library::PackLibraryApi;
    let fake = FakePackLibraryApi::new();
    let draft = block(fake.open_pack_for_edit(PackRef::issue(1))).expect("draft");
    assert!(draft.members[0].locks.any());
    assert!(draft::LOCKED_SENTENCE.contains("never saved"));
    // The locked parts are counts: the draft has no field that could hold the prompt or its label.
    assert_eq!(draft.members[0].locks.prompts, 1);
}
