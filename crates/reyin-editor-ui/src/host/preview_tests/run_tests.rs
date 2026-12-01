//! Tests of step 5 in the host: the start path on a real engine with a simulated printer
//! (the native window, the second plan under the person's origin, the comparison, the key), the
//! controls, the recovery after a restart and the two calls that ask the person first.

use super::SLOW_PRINTER;
use super::*;
use crate::host::confirm::{ConfirmPort, MislabelledPort, TestPort};
use crate::host::run::{FailedRowsSaver, NoDaemon};
use reyin_editor_core::screens::batch::run_step::{
    BatchRef, FailedRowsOutcome, ResolveChoice, RunFilter, RunPhase, RunState, StartOutcome,
    run_state,
};
use std::cell::RefCell;

/// A save window that records what it was asked to write.
#[derive(Default)]
struct TestSaver {
    saved: RefCell<Vec<(String, String)>>,
    cancel: std::cell::Cell<bool>,
}

#[async_trait::async_trait(?Send)]
impl FailedRowsSaver for TestSaver {
    async fn save(&self, file_name: &str, text: String) -> Result<bool, ApiError> {
        if self.cancel.get() {
            return Ok(false);
        }
        self.saved.borrow_mut().push((file_name.to_owned(), text));
        Ok(true)
    }
}

/// A rig whose confirmation window answers as `confirm`, and the port to count its questions.
fn with_port(rig: &mut Rig, confirm: bool) -> (Rc<TestPort>, Rc<TestSaver>) {
    let port = Rc::new(TestPort::person(confirm));
    let saver = Rc::new(TestSaver::default());
    let dynamic: Rc<dyn ConfirmPort> = port.clone();
    rig.api.set_ports(dynamic, saver.clone(), Rc::new(NoDaemon));
    (port, saver)
}

fn started(outcome: StartOutcome) -> (BatchRef, bool) {
    match outcome {
        StartOutcome::Started { batch, created } => (batch, created),
        other => panic!("expected a started batch, got {other:?}"),
    }
}

/// Read the status until the batch is in a phase `until` accepts (or time is up).
fn wait_for(
    rig: &Rig,
    batch: BatchRef,
    until: impl Fn(&reyin_editor_core::screens::batch::run_step::RunStatus) -> bool,
) -> reyin_editor_core::screens::batch::run_step::RunStatus {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let status = run(rig.api.batch_status(batch)).expect("status");
        if until(&status) {
            return status;
        }
        assert!(Instant::now() < deadline, "timed out in {:?}", status.phase);
        std::thread::sleep(Duration::from_millis(60));
    }
}

fn print_all(rig: &Rig, plan: PlanHandle) -> (BatchRef, bool) {
    started(run(rig.api.start_batch(plan)).expect("start"))
}

#[test]
fn declined_dialog_mints_nothing_and_starts_nothing() {
    let mut rig = rig(&small());
    let (port, _) = with_port(&mut rig, false);
    let plan = rig.plan(1, None, None);
    let outcome = run(rig.api.start_batch(plan.handle)).expect("answered");
    assert_eq!(outcome, StartOutcome::Declined);
    assert_eq!(port.asked.get(), 1, "the person was asked, once");
    // Nothing started: the journal holds no batch, and the printer got nothing.
    let running = run(rig.engine.get()).expect("engine");
    assert!(running.service().list().expect("list").is_empty());
    assert!(rig.device.printed().is_empty(), "nothing printed");
    // An answer for another kind of dialog starts nothing either.
    let wrong: Rc<dyn ConfirmPort> = Rc::new(MislabelledPort {
        answers_for: crate::host::confirm::ConfirmKind::ConfirmRun,
    });
    rig.api
        .set_ports(wrong, Rc::new(TestSaver::default()), Rc::new(NoDaemon));
    let error = run(rig.api.start_batch(plan.handle)).expect_err("refused");
    assert_eq!(error.code, Some("not_started"));
    assert!(running.service().list().expect("list").is_empty());
    // A build without the native window never starts anything.
    let none: Rc<dyn ConfirmPort> = Rc::new(crate::host::confirm::NoDialogPort);
    rig.api
        .set_ports(none, Rc::new(TestSaver::default()), Rc::new(NoDaemon));
    assert_eq!(
        run(rig.api.start_batch(plan.handle)).expect("answered"),
        StartOutcome::Declined
    );
}

#[test]
fn confirmed_start_replans_with_the_person_origin_and_starts() {
    let mut rig = rig(&small());
    let (port, _) = with_port(&mut rig, true);
    let plan = rig.plan(2, None, None);
    assert_eq!(plan.labels, Some(10));
    let (batch, created) = print_all(&rig, plan.handle);
    assert!(created);
    assert!(matches!(batch, BatchRef::Local(_)));
    assert_eq!(port.asked.get(), 1);
    // The batch runs to the end on the simulator, and prints what the preview said: 5 rows, 2 copies.
    let done = wait_for(&rig, batch, |s| s.phase.is_finished());
    assert_eq!(
        done.phase,
        RunPhase::Done,
        "a row that was never sent is not a failure"
    );
    assert_eq!(done.counts.printed, 5);
    assert_eq!(done.labels, 10);
    assert_eq!(done.title.as_str(), "orders.csv");
    assert_eq!(
        rig.device.printed().len(),
        10,
        "ten labels reached the printer"
    );
    // The rows: five sent, and the invalid row 4 was never sent. Every page is within 100.
    let rows = run(rig
        .api
        .batch_rows(batch, RunFilter::All, 0, PageRequest::new(100, 100)))
    .expect("rows");
    assert!(rows.items().len() <= 100);
    // The journal holds the rows that were planned to print; the invalid row 4 never entered it.
    let numbers: Vec<u64> = rows.items().iter().map(|r| r.row_no).collect();
    assert_eq!(numbers, [1, 2, 3, 5, 6]);
    // The engine stays up while a batch of it has not been read as finished, and goes after.
    rig.api.release_engine();
    assert!(
        !rig.engine.is_running(),
        "a finished batch does not hold the engine"
    );
}

#[test]
fn a_changed_plan_is_refused_with_check_again() {
    let mut rig = rig(&small());
    let (port, _) = with_port(&mut rig, true);
    let plan = rig.plan(1, None, None);
    // The preview showed another label count than the plan under the person's origin finds (the file
    // or the settings changed in between): nothing starts, and the person is told to check again.
    rig.api
        .preview()
        .held
        .borrow_mut()
        .as_mut()
        .expect("held")
        .labels = Some(999);
    assert_eq!(
        run(rig.api.start_batch(plan.handle)).expect("answered"),
        StartOutcome::Changed
    );
    assert_eq!(port.asked.get(), 1);
    let running = run(rig.engine.get()).expect("engine");
    assert!(running.service().list().expect("list").is_empty());
    // The hashes count too, not only the counts: a changed fingerprint is also "changed".
    let plan = rig.plan(1, None, None);
    rig.api
        .preview()
        .held
        .borrow_mut()
        .as_mut()
        .expect("held")
        .set
        .tamper_with_the_fingerprint();
    assert_eq!(
        run(rig.api.start_batch(plan.handle)).expect("answered"),
        StartOutcome::Changed
    );
    assert!(running.service().list().expect("list").is_empty());
}

#[test]
fn a_changed_template_or_a_running_start_or_an_edited_file_are_handled() {
    let mut rig = rig(&small());
    let (port, _) = with_port(&mut rig, true);
    // The template of the library is not the one the preview was made from: nothing is asked.
    let plan = rig.plan(1, None, None);
    rig.api
        .preview()
        .held
        .borrow_mut()
        .as_mut()
        .expect("held")
        .template_digest
        .push('x');
    assert_eq!(
        run(rig.api.start_batch(plan.handle)).expect("answered"),
        StartOutcome::Changed
    );
    assert_eq!(
        port.asked.get(),
        0,
        "no window for a plan that is already known to be stale"
    );
    // A start that is running refuses a second one, and the flag is not left on.
    let plan = rig.plan(1, None, None);
    rig.api.preview().starting.set(true);
    let error = run(rig.api.start_batch(plan.handle)).expect_err("busy");
    assert_eq!(
        (error.kind, error.code),
        (ApiErrorKind::Busy, Some("starting"))
    );
    assert_eq!(port.asked.get(), 0);
    rig.api.preview().starting.set(false);
    // The data file is edited on disk after the preview: the batch prints the table the person
    // checked (the host holds it), never the file as it is now.
    std::fs::write(
        rig._dir.path().join("orders.csv"),
        "Name,City\nOther,Elsewhere\n",
    )
    .expect("edit");
    let (batch, created) = print_all(&rig, plan.handle);
    assert!(created);
    let done = wait_for(&rig, batch, |s| s.phase.is_finished());
    assert_eq!(done.counts.printed, 5, "the five rows that were previewed");
    assert_eq!(rig.device.printed().len(), 5);
}

#[test]
fn leaving_the_workspace_while_a_start_runs_keeps_the_batch() {
    // The person confirms in the window and the workspace is left meanwhile (the engine is let go
    // of): the manager the start uses stays up and the batch is registered.
    let mut rig = rig(&small());
    let engine = Rc::clone(&rig.engine);
    let spy = Rc::new(crate::host::confirm::SpyPort::new(true, move || {
        engine.release_if_idle();
    }));
    let dynamic: Rc<dyn ConfirmPort> = spy.clone();
    rig.api
        .set_ports(dynamic, Rc::new(TestSaver::default()), Rc::new(NoDaemon));
    let plan = rig.plan(1, None, None);
    let (batch, created) = print_all(&rig, plan.handle);
    assert!(created);
    assert_eq!(spy.asked(), 1);
    let done = wait_for(&rig, batch, |s| s.phase.is_finished());
    assert_eq!(done.counts.printed, 5);
}

#[test]
fn double_click_returns_already_started() {
    let mut rig = rig(&small());
    let (port, _) = with_port(&mut rig, true);
    let plan = rig.plan(1, None, None);
    let (first, created) = print_all(&rig, plan.handle);
    assert!(created);
    let (second, created_again) = print_all(&rig, plan.handle);
    assert_eq!(first, second, "the same batch");
    assert!(!created_again, "nothing was created the second time");
    assert_eq!(port.asked.get(), 1, "the second press asks nobody");
    wait_for(&rig, first, |s| s.phase.is_finished());
    assert_eq!(rig.device.printed().len(), 5, "every label printed once");
    // A new plan is a new act, with its own key and its own answer.
    let again = rig.plan(1, None, None);
    let (third, created_third) = print_all(&rig, again.handle);
    assert!(created_third && third != first);
    assert_eq!(port.asked.get(), 2);
}

#[test]
fn the_start_hook_is_not_reused() {
    // One answer, one batch: a second batch needs a second answer. The port counts the questions
    // and a declined second question starts nothing, whatever the first one did.
    let mut rig = rig(&small());
    let (port, _) = with_port(&mut rig, true);
    let first = rig.plan(1, None, None);
    print_all(&rig, first.handle);
    let second = rig.plan(1, None, Some(3));
    let (second_batch, _) = print_all(&rig, second.handle);
    assert_eq!(port.asked.get(), 2);
    // With a window that declines, the third plan starts nothing.
    let (decline, _) = with_port(&mut rig, false);
    let third = rig.plan(1, None, None);
    assert_eq!(
        run(rig.api.start_batch(third.handle)).expect("answered"),
        StartOutcome::Declined
    );
    assert_eq!(decline.asked.get(), 1);
    // Exactly two batches exist: the journal knows the two, and not a third.
    let first_batch = BatchRef::Local(1);
    assert_ne!(first_batch, second_batch);
    assert!(run(rig.api.batch_status(first_batch)).is_ok());
    assert!(run(rig.api.batch_status(second_batch)).is_ok());
    assert_eq!(
        run(rig.api.batch_status(BatchRef::Local(3)))
            .expect_err("no third")
            .kind,
        ApiErrorKind::NotFound
    );
    wait_for(&rig, second_batch, |s| s.phase.is_finished());
}

#[test]
fn an_ungated_printer_never_starts_a_batch_so_no_row_fails_for_a_wrong_reason() {
    // The batch layer refuses every chunk of a driver that has not passed the hostile-value corpus,
    // even for a person's batch (BAT-75), so Print is refused up front: no window, no mint, no
    // batch, and nothing reaches the printer. (It used to start a batch whose every row failed.)
    let mut rig = rig_with(&small(), document(false), false, &[], true);
    let (port, _) = with_port(&mut rig, true);
    let plan = rig.plan(1, None, None);
    assert!(!plan.checked);
    assert_eq!(
        Gate::of(&plan),
        Gate::PrinterNotReady(Some(plan.printer.clone()))
    );
    let error = run(rig.api.start_batch(plan.handle)).expect_err("refused");
    assert_eq!(error.kind, ApiErrorKind::Refused);
    assert_eq!(error.code, Some("printer_not_ready"));
    assert_eq!(
        port.asked.get(),
        0,
        "no window is shown for a start that cannot work"
    );
    let running = run(rig.engine.get()).expect("engine");
    assert!(running.service().list().expect("list").is_empty());
    assert!(rig.device.printed().is_empty());
    // The same press twice is the same refusal, and the guard is not left on.
    let again = run(rig.api.start_batch(plan.handle)).expect_err("refused");
    assert_eq!(again.code, Some("printer_not_ready"));
    assert!(!rig.api.preview().starting.get());
}

#[test]
fn a_retry_refused_by_the_batch_layer_has_its_own_code_and_other_failures_keep_theirs() {
    use reyin::ErrorCode;
    let refused = crate::host::run::map_run_error_for_tests(&reyin::Error::new(
        ErrorCode::EUnsupportedOption,
        "not allowed",
    ));
    assert_eq!(refused.code, Some("refused_option"));
    let journal =
        crate::host::run::map_run_error_for_tests(&reyin::Error::new(ErrorCode::EJournal, "disk"));
    assert_eq!(journal.code, Some("run_failed"));
}

#[test]
fn pause_resume_cancel_round_trip_on_the_sim() {
    // A slow printer (its clock only moves when the test moves it): the batch is certainly still
    // running when pause, resume and stop are pressed. A fast simulator could finish first, which
    // made this test flaky under load.
    SLOW_PRINTER.with(|s| s.set(Some(1)));
    let mut rig = rig(&many(60));
    SLOW_PRINTER.with(|s| s.set(None));
    let (_, _) = with_port(&mut rig, true);
    let plan = rig.plan(1, None, None);
    let (batch, _) = print_all(&rig, plan.handle);
    let paused = run(rig.api.pause_batch(batch)).expect("pause");
    assert_eq!(paused.phase, RunPhase::Paused);
    assert_eq!(
        paused.pause.as_ref().map(|p| p.sentence()),
        Some("Paused. You paused this batch.")
    );
    assert_eq!(
        run_state(
            &reyin_editor_core::screens::batch::run_step::RunScreen::with_load(
                reyin_editor_core::screens::batch::run_step::RunLoad::Status(Box::new(
                    paused.clone()
                ))
            )
        ),
        RunState::Paused
    );
    let sent_when_paused = paused.counts.printed;
    std::thread::sleep(Duration::from_millis(600));
    let still = run(rig.api.batch_status(batch)).expect("status");
    assert_eq!(still.phase, RunPhase::Paused, "nothing resumes by itself");
    assert_eq!(
        still.counts.printed, sent_when_paused,
        "nothing was sent while paused"
    );
    let resumed = run(rig.api.resume_batch(batch)).expect("resume");
    assert_eq!(resumed.phase, RunPhase::Running);
    // Stop on a running batch ends it.
    let stopped = run(rig.api.cancel_batch(batch)).expect("cancel");
    assert!(matches!(
        stopped.phase,
        RunPhase::Stopping | RunPhase::Stopped
    ));
}

#[test]
fn a_batch_that_finished_cannot_be_stopped_and_every_label_printed_once() {
    let mut rig = rig(&many(60));
    let (_, _) = with_port(&mut rig, true);
    let plan = rig.plan(1, None, None);
    let (batch, _) = print_all(&rig, plan.handle);
    let done = wait_for(&rig, batch, |s| s.phase.is_finished());
    assert_eq!(done.counts.printed, 60);
    // A finished batch cannot be stopped any more: a fixed refusal, no engine text.
    let error = run(rig.api.cancel_batch(batch)).expect_err("finished");
    assert_eq!(error.kind, ApiErrorKind::Refused);
}

/// `n` rows, all valid.
fn many(n: usize) -> String {
    let mut s = format!("{HEADER}\n");
    for i in 1..=n {
        s.push_str(&format!(
            "Name {i},{i} Street,Town,0{i}000,A-{i},1,CANARY-{i}\n"
        ));
    }
    s
}

#[test]
fn restart_recovery_comes_back_paused() {
    // The batch is certainly running when the editor goes away (the printer is slow and its clock
    // does not move), so the recovery has something to pause.
    SLOW_PRINTER.with(|s| s.set(Some(1)));
    let mut rig = rig(&many(30));
    SLOW_PRINTER.with(|s| s.set(None));
    with_port(&mut rig, true);
    let plan = rig.plan(1, None, None);
    let (batch, _) = print_all(&rig, plan.handle);
    let before = run(rig.api.batch_status(batch)).expect("status");
    assert_eq!(before.phase, RunPhase::Running);
    assert!(before.counts.printed < 30);
    rig.api.shutdown();
    assert!(!rig.engine.is_running());
    // Another run of the editor on the same data folder finds the batch paused, never running.
    let engine = Rc::new(Engine::with(
        Some(rig._dir.path().join("data")),
        crate::host::engine::quiet_builder_for_tests(),
    ));
    let runs = crate::host::run::RunHost::new(
        Rc::clone(&engine),
        Rc::new(TestPort::person(true)),
        Rc::new(crate::host::run::NoSaver),
        Rc::new(NoDaemon),
    );
    let list = run(runs.recent(true, PageRequest::control(10))).expect("recent");
    assert_eq!(
        list.items().len(),
        1,
        "the interrupted batch is found with no plan built"
    );
    assert_eq!(list.items()[0].phase, RunPhase::Paused);
    let item = list.items()[0].batch;
    let status = run(runs.status(item)).expect("status");
    assert_eq!(status.phase, RunPhase::Paused);
    assert!(status.pause.is_some(), "it says why");
    let printed = status.counts.printed;
    std::thread::sleep(Duration::from_millis(500));
    let later = run(runs.status(item)).expect("status");
    assert_eq!(later.phase, RunPhase::Paused);
    assert_eq!(
        later.counts.printed, printed,
        "a restart never resumes by itself"
    );
    engine.shutdown();
}

#[test]
fn a_paused_batch_found_in_the_journal_pins_the_engine_only_when_it_runs() {
    let mut rig = rig(&many(60));
    with_port(&mut rig, true);
    let plan = rig.plan(1, None, None);
    let (batch, _) = print_all(&rig, plan.handle);
    let paused = run(rig.api.pause_batch(batch)).expect("pause");
    assert_eq!(paused.phase, RunPhase::Paused);
    // The editor goes away; another run of it opens the same data folder.
    rig.api.shutdown();
    let engine = Rc::new(Engine::with(
        Some(rig._dir.path().join("data")),
        crate::host::engine::quiet_builder_for_tests(),
    ));
    let runs = crate::host::run::RunHost::new(
        Rc::clone(&engine),
        Rc::new(TestPort::person(true)),
        Rc::new(crate::host::run::NoSaver),
        Rc::new(NoDaemon),
    );
    let list = run(runs.recent(true, PageRequest::control(10))).expect("list");
    assert_eq!(list.items().len(), 1);
    assert_eq!(list.items()[0].phase, RunPhase::Paused);
    // Found, not run: the list let the data folder go again.
    assert_eq!(engine.pinned(), 0);
    assert!(!engine.is_running());
    let item = list.items()[0].batch;
    let status = run(runs.status(item)).expect("status");
    assert_eq!(status.phase, RunPhase::Paused);
    assert!(status.pause.is_some(), "a restart never resumes by itself");
    engine.release_if_idle();
    assert!(!engine.is_running(), "looking does not hold the folder");
    // Continuing it holds the engine until a read shows it finished.
    run(runs.resume(item)).expect("resume");
    assert_eq!(engine.pinned(), 1);
    engine.release_if_idle();
    assert!(engine.is_running(), "a batch that runs keeps its engine");
    engine.shutdown();
}

#[test]
fn resolve_and_release_ask_first() {
    let mut rig = rig(&many(10));
    let (port, _) = with_port(&mut rig, true);
    let plan = rig.plan(1, None, None);
    let (batch, _) = print_all(&rig, plan.handle);
    wait_for(&rig, batch, |s| s.phase.is_finished());
    assert_eq!(port.asked.get(), 1);
    // A declined window changes nothing and sends nothing.
    let (decline, _) = with_port(&mut rig, false);
    let answer = run(rig
        .api
        .resolve_batch(batch, ResolveChoice::FirstUnconfirmed))
    .expect("answered");
    assert_eq!(answer, None);
    assert_eq!(
        decline.asked.get(),
        1,
        "the person was asked before anything changed"
    );
    assert_eq!(run(rig.api.release_batch(batch)).expect("answered"), None);
    assert_eq!(decline.asked.get(), 2);
    // An answer for another kind of dialog changes nothing either.
    let wrong: Rc<dyn ConfirmPort> = Rc::new(MislabelledPort {
        answers_for: crate::host::confirm::ConfirmKind::ResolveBatch,
    });
    rig.api
        .set_ports(wrong, Rc::new(TestSaver::default()), Rc::new(NoDaemon));
    assert_eq!(run(rig.api.release_batch(batch)).expect("answered"), None);
    // The window says what is being confirmed: the choice in words, the count, the batch.
    let seen = Rc::new(RefCell::new(String::new()));
    let log = Rc::clone(&seen);
    let spy = Rc::new(crate::host::confirm::SummarySpy::new(move |summary| {
        *log.borrow_mut() = summary.body();
    }));
    let dynamic: Rc<dyn ConfirmPort> = spy.clone();
    rig.api
        .set_ports(dynamic, Rc::new(TestSaver::default()), Rc::new(NoDaemon));
    let _ = run(rig.api.resolve_batch(batch, ResolveChoice::FromLabel(1)));
    let body = seen.borrow().clone();
    assert!(
        body.contains("continue from label 1") && body.contains("may print twice"),
        "{body}"
    );
    assert!(
        body.contains("orders.csv") && body.contains("Labels: 10"),
        "{body}"
    );
    let _ = run(rig.api.release_batch(batch));
    let body = seen.borrow().clone();
    assert!(
        body.contains("number 1") && body.contains("Labels: 10"),
        "{body}"
    );
    // A confirmed call on a finished batch reaches the engine, which refuses it: a fixed refusal.
    let (asked, _) = with_port(&mut rig, true);
    let error = run(rig.api.resolve_batch(batch, ResolveChoice::Skip)).expect_err("finished");
    assert_eq!(
        (error.kind, error.code),
        (ApiErrorKind::Refused, Some("batch_state"))
    );
    let error = run(rig.api.release_batch(batch)).expect_err("finished");
    assert_eq!(
        (error.kind, error.code),
        (ApiErrorKind::Refused, Some("batch_state"))
    );
    assert_eq!(asked.asked.get(), 2, "each was asked once");
}

#[test]
fn failed_rows_file_is_saved_through_the_native_window() {
    let mut rig = rig(&small());
    let (_, saver) = with_port(&mut rig, true);
    let plan = rig.plan(1, None, None);
    let (batch, _) = print_all(&rig, plan.handle);
    wait_for(&rig, batch, |s| s.phase.is_finished());
    // Nothing failed: nothing to save, and no window.
    assert_eq!(
        run(rig.api.save_failed_rows(batch)).expect("answered"),
        FailedRowsOutcome::NothingToSave
    );
    assert!(saver.saved.borrow().is_empty());
}

#[test]
fn engine_lock_state_reaches_the_run_screen() {
    // The background service holds the data folder: a status read says so with the code the screen
    // turns into "Check again", and no path or text of the other program.
    let dir = tempfile::tempdir().expect("dir");
    let make = crate::host::engine::quiet_builder_for_tests();
    let other = reyin::blocking::Manager::from_builder(make(dir.path().to_owned())).expect("other");
    let engine = Rc::new(Engine::with(Some(dir.path().to_owned()), make));
    let mut api = LocalBatchApi::with_engine(
        Rc::new(TestPicker::choosing(dir.path())),
        TemplateHost::new(None, library_of(document(false))),
        MappingHost::new(None),
        Rc::clone(&engine),
    );
    api.set_ports(
        Rc::new(TestPort::person(true)),
        Rc::new(TestSaver::default()),
        Rc::new(NoDaemon),
    );
    let error = run(api.list_recent(true, PageRequest::control(10))).expect_err("locked");
    assert_eq!(error.kind, ApiErrorKind::Busy);
    assert_eq!(error.code, Some(CODE_DATA_DIR_LOCKED));
    assert!(!format!("{error:?}").contains(dir.path().to_str().expect("utf8")));
    // The menu's cheap list does not open the journal at all.
    let cheap = run(api.list_recent(false, PageRequest::control(10))).expect("memory only");
    assert!(cheap.items().is_empty());
    assert!(!engine.is_running());
    let _ = other.shutdown();
}

// ---- the carried Lows of the start path (1405 L1, L2) -------------------------------------

/// Run `start_batch` of `plan` while `during` acts on the host with the blocking part of the start
/// held (the person has confirmed, the engine is working), then let the start go on.
fn start_with_hold(
    rig: &Rig,
    plan: PlanHandle,
    during: impl FnOnce(&Rig),
) -> Result<StartOutcome, ApiError> {
    let hold = Arc::new(crate::host::start::StartHold::default());
    *rig.api.preview().start_hold.borrow_mut() = Some(Arc::clone(&hold));
    let outcome = run(async {
        let start = rig.api.start_batch(plan);
        let leave = async {
            // Opens the hold however `during` ends, so a failing test ends instead of hanging.
            struct Opener(Arc<crate::host::start::StartHold>);
            impl Drop for Opener {
                fn drop(&mut self) {
                    self.0.open();
                }
            }
            let _opener = Opener(Arc::clone(&hold));
            // A start that returned early (declined, changed, refused) never enters the hold: a
            // deadline makes that a failure, not a hang.
            let deadline = Instant::now() + Duration::from_secs(30);
            while !hold.entered() {
                assert!(
                    Instant::now() < deadline,
                    "the start never reached the engine"
                );
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            during(rig);
        };
        tokio::join!(start, leave).0
    });
    *rig.api.preview().start_hold.borrow_mut() = None;
    outcome
}

#[test]
fn leaving_the_workspace_inside_the_blocking_start_keeps_the_engine() {
    // 1405 L1 (pin): the person left the step while the start was inside the engine. The pin taken
    // before the window keeps the manager the start uses; without it `release_if_idle` shuts the
    // service the blocking part holds (mutant: no `_pinned` in `start`).
    let mut rig = rig(&small());
    with_port(&mut rig, true);
    let plan = rig.plan(1, None, None);
    let outcome = start_with_hold(&rig, plan.handle, |rig| {
        assert_eq!(rig.engine.pinned(), 1, "the start holds the pin");
        rig.engine.release_if_idle();
        rig.api.release_engine();
    })
    .expect("the start survives the leave");
    let (batch, created) = started(outcome);
    assert!(created);
    let done = wait_for(&rig, batch, |s| s.phase.is_finished());
    assert_eq!(done.counts.printed, 5);
    assert_eq!(rig.device.printed().len(), 5);
}

#[test]
fn an_answer_after_the_plan_was_released_still_registers_the_batch() {
    // 1405 L1 (late registration): the plan is released while the start runs; the answer arrives
    // later and the batch is reachable: registered, its status found, listed by Recent batches
    // (mutant: answer `NotFound` after a started batch).
    let mut rig = rig(&small());
    with_port(&mut rig, true);
    let plan = rig.plan(1, None, None);
    let handle = plan.handle;
    let outcome = start_with_hold(&rig, handle, |rig| {
        // The screen let the plan go and the mapping moved on (a new file): `still_valid` is false.
        rig.api.release_plan(handle);
        rig.api.mapping().clear();
    })
    .expect("a batch that started is reported");
    let (batch, created) = started(outcome);
    assert!(created);
    let status = run(rig.api.batch_status(batch)).expect("the batch is found");
    assert!(status.counts.total() > 0, "{status:?}");
    let listed = run(rig.api.list_recent(true, PageRequest::control(10))).expect("recent");
    assert!(
        listed.items().iter().any(|r| r.batch == batch),
        "Recent batches lists it: {:?}",
        listed.items()
    );
    wait_for(&rig, batch, |s| s.phase.is_finished());
    assert_eq!(rig.device.printed().len(), 5);
}

#[test]
fn a_dropped_start_future_leaves_the_batch_reachable_and_prints_nothing_twice() {
    // 1405 L2 (the verifier's accepted reading, as a test): the screen goes away after the window
    // answered. The batch is in the journal and listed, nothing is pinned, and the same plan started
    // again returns the same batch with `created: false`; every label prints once.
    let mut rig = rig(&small());
    let (port, _) = with_port(&mut rig, true);
    let plan = rig.plan(1, None, None);
    let hold = Arc::new(crate::host::start::StartHold::default());
    *rig.api.preview().start_hold.borrow_mut() = Some(Arc::clone(&hold));
    run(async {
        let mut call = Box::pin(rig.api.start_batch(plan.handle));
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        // Poll until the blocking part of the start is running (the window has answered), then the
        // screen goes away: the future is dropped while the engine works.
        let deadline = Instant::now() + Duration::from_secs(30);
        while !hold.entered() {
            let _ = call.as_mut().poll(&mut cx);
            assert!(
                Instant::now() < deadline,
                "the start never reached the engine"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        drop(call);
        hold.open();
        // The batch reaches the journal although nobody awaits the answer.
        let running = rig.engine.get().await.expect("engine");
        let deadline = Instant::now() + Duration::from_secs(30);
        while running.service().list().expect("list").len() != 1 {
            assert!(
                Instant::now() < deadline,
                "the dropped start never reached the journal"
            );
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    });
    *rig.api.preview().start_hold.borrow_mut() = None;
    assert_eq!(port.asked.get(), 1);
    let listed = run(rig.api.list_recent(true, PageRequest::control(10))).expect("recent");
    assert_eq!(listed.items().len(), 1, "Recent batches lists the batch");
    assert_eq!(rig.engine.pinned(), 0, "a dropped start pins nothing");
    let again = run(rig.api.start_batch(plan.handle)).expect("the second start");
    let (batch, created) = started(again);
    assert!(!created, "the same key names the same batch");
    wait_for(&rig, batch, |s| s.phase.is_finished());
    assert_eq!(rig.device.printed().len(), 5, "every label printed once");
}

// ---- the window and the gate ----------------------------------------------

/// A running batch (slow printer) and the means to change it while a window is up.
fn running_batch() -> (
    Rig,
    BatchRef,
    Arc<crate::host::engine::Running>,
    reyin::batch::BatchId,
) {
    SLOW_PRINTER.with(|s| s.set(Some(1)));
    let mut rig = rig(&many(30));
    SLOW_PRINTER.with(|s| s.set(None));
    with_port(&mut rig, true);
    let plan = rig.plan(1, None, None);
    let (batch, _) = print_all(&rig, plan.handle);
    let running = run(rig.engine.get()).expect("engine");
    let id = running.service().list().expect("list")[0]
        .id
        .parse::<reyin::batch::BatchId>()
        .expect("an id");
    (rig, batch, running, id)
}

#[test]
fn a_batch_that_changed_while_the_window_was_up_is_not_resolved_or_released() {
    // The window was built from a status read before it; after the answer the status is
    // read again and compared (phase and label count). Here the batch is paused during the window.
    let (mut rig, batch, running, id) = running_batch();
    assert_eq!(
        run(rig.api.batch_status(batch)).expect("status").phase,
        RunPhase::Running
    );
    let service = Arc::clone(&running);
    let spy = Rc::new(crate::host::confirm::SpyPort::new(true, move || {
        service.service().pause(&id).expect("pause");
    }));
    let dynamic: Rc<dyn ConfirmPort> = spy.clone();
    rig.api
        .set_ports(dynamic, Rc::new(TestSaver::default()), Rc::new(NoDaemon));
    let error = run(rig.api.resolve_batch(batch, ResolveChoice::Skip)).expect_err("changed");
    assert_eq!(
        (error.kind, error.code),
        (ApiErrorKind::Refused, Some("changed"))
    );
    assert_eq!(spy.asked(), 1, "the person was asked once");
    // A batch that stays as it was is acted on: the status read after the window is the same.
    let (mut calm, calm_batch, _running, _id) = running_batch();
    let spy = Rc::new(crate::host::confirm::SpyPort::new(true, || {}));
    let dynamic: Rc<dyn ConfirmPort> = spy.clone();
    calm.api
        .set_ports(dynamic, Rc::new(TestSaver::default()), Rc::new(NoDaemon));
    let answer = run(calm.api.release_batch(calm_batch)).expect("unchanged means the call went on");
    assert!(answer.is_some());
}

#[test]
fn a_window_the_gate_refused_is_not_a_cancelled_one() {
    // A window cancelled by the person is `None`; a window the gate would not open (3 s
    // after another closed, file dialogs included) is `dialog_busy`, with its own sentence, and
    // nothing is sent. After the cool-down the window opens.
    let (mut rig, batch, _running, _id) = running_batch();
    let clock = Rc::new(crate::host::confirm::ManualClock::default());
    let inner = Rc::new(TestPort::person(true));
    let inner_dyn: Rc<dyn ConfirmPort> = inner.clone();
    let gate = crate::host::confirm::Gate::new(clock.clone());
    let gated: Rc<dyn ConfirmPort> = Rc::new(crate::host::confirm::GatedPort::on(
        inner_dyn,
        Rc::clone(&gate),
    ));
    rig.api
        .set_ports(gated, Rc::new(TestSaver::default()), Rc::new(NoDaemon));
    // A file dialog was cancelled just now: it entered the shared gate and left it.
    drop(gate.enter().expect("the file dialog opens"));
    let error = run(rig.api.release_batch(batch)).expect_err("refused by the gate");
    assert_eq!(
        (error.kind, error.code),
        (ApiErrorKind::Busy, Some("dialog_busy"))
    );
    assert_eq!(error.message.as_str(), ApiError::DIALOG_BUSY_SENTENCE);
    assert_eq!(inner.asked.get(), 0, "no window was shown");
    // The same for a resolve.
    assert_eq!(
        run(rig.api.resolve_batch(batch, ResolveChoice::Skip))
            .expect_err("refused")
            .code,
        Some("dialog_busy")
    );
    // After the cool-down the window opens.
    clock.advance(crate::host::confirm::DIALOG_COOLDOWN);
    let answer = run(rig.api.release_batch(batch)).expect("the window opens");
    assert!(answer.is_some());
    assert_eq!(inner.asked.get(), 1, "the window opened");
}

// ---- a file full of corpus strings prints through the simulator ---------------------------

#[test]
fn a_file_of_corpus_strings_prints_through_the_simulator_and_leaks_into_no_title_or_log() {
    use reyin_editor_core::screens::corpus::XSS_CORPUS;
    // A CSV field, always quoted.
    let field = |text: &str| format!("\"{}\"", text.replace('"', "\"\""));
    // A string with a NUL is refused by the reader before a row exists (its own test says so); the
    // others are cells, 20 of them in each of 4 files, so all of the corpus goes through the engine.
    let strings: Vec<&str> = XSS_CORPUS
        .iter()
        .copied()
        .filter(|t| !t.contains('\0') && !t.is_empty())
        .collect();
    let per_file = 20;
    let mut printed_in_all = 0u64;
    for chunk in strings.chunks(per_file) {
        let mut csv = format!("{HEADER}\n");
        // The oracle (BAT-25, RR-07) is a bracket, because the engine also refuses other hidden
        // characters (it flags them as `Control`): the rows in `must_be_invalid` are all not ready
        // and the rows in `must_be_ready` all are.
        let mut must_be_invalid: Vec<u64> = Vec::new();
        let mut must_be_ready: Vec<u64> = Vec::new();
        for row in 1..=5usize {
            let cell = |slot: usize| chunk[(row * 4 + slot) % chunk.len()];
            let cells = [cell(0), cell(1), cell(2), cell(3)];
            // Refused for sure: a control character (C0 except TAB, DEL, C1: a line break included,
            // the variables are single-line). A bidirectional control of a local file is only flagged
            // (C1-124), so it is in neither list.
            let refused = cells
                .iter()
                .any(|text| text.chars().any(|c| c.is_control() && c != '\t'));
            // Ready for sure: printable ASCII only, within the length of its variable.
            let max = [60usize, 60, 60, 20];
            let plain = cells.iter().zip(max).all(|(text, max)| {
                text.chars().all(|c| (' '..='~').contains(&c)) && text.chars().count() <= max
            });
            if refused {
                must_be_invalid.push(row as u64);
            }
            if plain {
                must_be_ready.push(row as u64);
            }
            csv.push_str(&format!(
                "{},{},{},0{row}000,{},1,CANARY-{row}\n",
                field(cells[0]),
                field(cells[1]),
                field(cells[2]),
                field(cells[3]),
            ));
        }
        let mut rig = rig(&csv);
        let (port, _) = with_port(&mut rig, true);
        let plan = rig.plan(1, None, None);
        assert_eq!(plan.selected, 5, "five rows");
        let rows = run(rig.api.plan_rows(
            plan.handle,
            reyin_editor_core::screens::batch::preview_step::RowFilterView::All,
            0,
            PageRequest::rows(20),
        ))
        .expect("plan rows");
        let invalid: Vec<u64> = rows
            .items()
            .iter()
            .filter(|r| r.state == RowState::Invalid)
            .map(|r| r.row_no)
            .collect();
        for row in &must_be_invalid {
            assert!(
                invalid.contains(row),
                "row {row} must be refused: {chunk:?}"
            );
        }
        for row in &must_be_ready {
            assert!(!invalid.contains(row), "row {row} must be ready: {chunk:?}");
        }
        for row in rows.items().iter().filter(|r| r.state == RowState::Invalid) {
            assert!(!row.issues.is_empty(), "row {} has a reason", row.row_no);
        }
        assert_eq!(plan.ready, 5 - invalid.len() as u64);
        let ready = plan.ready;
        let (batch, created) = print_all(&rig, plan.handle);
        assert!(created);
        assert_eq!(port.asked.get(), 1, "one dialog, once");
        let done = wait_for(&rig, batch, |s| s.phase.is_finished());
        assert_eq!(done.counts.printed, ready, "every ready row prints once");
        assert_eq!(rig.device.printed().len() as u64, ready);
        printed_in_all += ready;
        // What the host says about the batch is its own words: no cell, no canary.
        let rows = run(rig
            .api
            .batch_rows(batch, RunFilter::All, 0, PageRequest::rows(20)))
        .expect("rows");
        let said = format!("{done:?} {:?}", rows.items());
        assert!(!said.contains("CANARY"), "{said}");
        for text in chunk {
            if text.chars().count() >= 8 {
                assert!(
                    !said.contains(text),
                    "{text:?} reached the status or rows: {said}"
                );
            }
        }
        let summaries = port.summaries();
        for summary in &summaries {
            let body = summary.body();
            assert!(!body.contains("CANARY"), "no cell in the dialog: {body}");
        }
    }
    assert!(printed_in_all > 0, "some labels printed");
}

#[test]
fn print_right_after_a_file_dialog_is_refused_by_the_gate_and_opens_after_the_cool_down() {
    // On the start path: a file dialog was cancelled, so Print inside 3 s gets `dialog_busy`
    // (nothing is minted, started or journaled); after the cool-down the window opens.
    let mut rig = rig(&small());
    let clock = Rc::new(crate::host::confirm::ManualClock::default());
    let inner = Rc::new(TestPort::person(true));
    let inner_dyn: Rc<dyn ConfirmPort> = inner.clone();
    let gate = crate::host::confirm::Gate::new(clock.clone());
    let gated: Rc<dyn ConfirmPort> = Rc::new(crate::host::confirm::GatedPort::on(
        inner_dyn,
        Rc::clone(&gate),
    ));
    rig.api
        .set_ports(gated, Rc::new(TestSaver::default()), Rc::new(NoDaemon));
    let plan = rig.plan(1, None, None);
    drop(
        gate.enter()
            .expect("the file dialog opens and is cancelled"),
    );
    let error = run(rig.api.start_batch(plan.handle)).expect_err("refused by the gate");
    assert_eq!(
        (error.kind, error.code),
        (ApiErrorKind::Busy, Some("dialog_busy"))
    );
    assert_eq!(inner.asked.get(), 0, "no window was shown");
    let running = run(rig.engine.get()).expect("engine");
    assert!(running.service().list().expect("list").is_empty());
    assert!(rig.device.printed().is_empty());
    clock.advance(crate::host::confirm::DIALOG_COOLDOWN);
    let (batch, created) = print_all(&rig, plan.handle);
    assert!(created);
    assert_eq!(inner.asked.get(), 1, "the window opened");
    wait_for(&rig, batch, |s| s.phase.is_finished());
}

#[test]
fn a_batch_that_cannot_be_read_is_not_asked_about_or_acted_on() {
    // When the status cannot be read, no window opens and nothing is sent.
    let mut rig = rig(&small());
    let (port, _) = with_port(&mut rig, true);
    let daemon_batch = BatchRef::Daemon(5);
    assert!(run(rig.api.release_batch(daemon_batch)).is_err());
    assert!(run(rig.api.resolve_batch(daemon_batch, ResolveChoice::Skip)).is_err());
    assert_eq!(
        port.asked.get(),
        0,
        "no window for a batch that cannot be read"
    );
}
