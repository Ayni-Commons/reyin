//! The controller of the pack flow: it owns the screen and the flow's handles, talks to the host
//! through [`PackApi`] and [`QueueApi`] (the batch adapter's file picker reads the file), and
//! turns [`PackEvent`]s into calls. It starts nothing itself: Print now and Add to queue are
//! asks, and the host asks the person in a window of the operating system.

use super::editor::EditorScreen;
use super::entry::EntryBuffer;
use super::library::{LibEvent, LibraryScreen, SavePanel};
use super::prompt::KeyBuffer;
use super::{FileLoad, PackEvent, PackScreen, PackView, Sent, failure_sentence};
use crate::host;
use dioxus::prelude::*;
use reyin_editor_core::screens::batch::data_step::ReadChoices;
use reyin_editor_core::screens::batch::preview_step::{DrawingAnswer, DrawingLoad, DrawingReason};
use reyin_editor_core::screens::pack::check::asks_for_key;
use reyin_editor_core::screens::pack::check::{CheckLoad, EntryStateView, PackLimit};
use reyin_editor_core::screens::pack::key::PromptState;
use reyin_editor_core::screens::pack::list::{PACK_PAGE, preselect};
use reyin_editor_core::screens::pack::send::{
    CHANGED_SENTENCE, PackRunAction, PackRunPhase, SendKind, SendOutcome, can_send, key_gate,
};
use reyin_editor_core::screens::pack::{PackFlow, PackRequest, PackStep};
use reyin_editor_core::screens::{ApiError, ApiErrorKind, PageRequest};
use std::time::Duration;

/// The notice when the plan of a typed form must be made again: the details were wiped when the
/// form closed, so they are typed again.
const ENTRY_AGAIN_SENTENCE: &str = "The details changed. Type them again to check the labels.";

/// How often a run is looked at while labels go out.
const POLL: Duration = Duration::from_secs(2);

/// The batch adapter (file picker and reader) and the pack and queue adapters.
struct Apis {
    batch: std::rc::Rc<dyn reyin_editor_core::screens::BatchApi>,
    pack: std::rc::Rc<dyn reyin_editor_core::screens::PackApi>,
    queue: std::rc::Rc<dyn reyin_editor_core::screens::QueueApi>,
    library: std::rc::Rc<dyn reyin_editor_core::screens::pack::library::PackLibraryApi>,
}

impl Apis {
    fn installed() -> Option<Self> {
        let batch = host::installed()?.batch;
        let packs = host::installed_packs()?;
        Some(Self {
            batch,
            pack: packs.pack,
            queue: packs.queue,
            library: packs.library,
        })
    }
}

fn code_of(error: &ApiError) -> Option<&'static str> {
    match error.kind {
        ApiErrorKind::Limit => error.code,
        _ => error.code,
    }
}

#[derive(Clone, Copy)]
struct Ctx {
    screen: Signal<PackScreen>,
    flow: Signal<PackFlow>,
    /// The typed key. It lives here and in the key box, and nowhere else.
    key: KeyBuffer,
    /// The public fields typed in the entry form: the draft, wiped on leaving the form.
    entry: EntryBuffer,
}

impl Ctx {
    fn set_notice(mut self, notice: Option<&'static str>) {
        self.screen.write().notice = notice;
    }

    async fn load_packs(mut self) {
        let Some(h) = Apis::installed() else { return };
        match h
            .pack
            .list_packs(0, PageRequest::new(PACK_PAGE, PACK_PAGE))
            .await
        {
            Ok(page) => {
                let mut s = self.screen.write();
                s.packs_more = page.next.is_some();
                s.packs = page.items().to_vec();
            }
            Err(_) => self.set_notice(Some("Reyin could not list your packs.")),
        }
    }

    /// The runs a restart left waiting: found when the workspace opens.
    async fn load_recovered(mut self) {
        let Some(h) = Apis::installed() else { return };
        if let Ok(found) = h.pack.recovered_runs().await {
            self.screen.write().recovered = found;
        }
    }

    /// Continue (asks in a window of the operating system) or stop a run found in the journal.
    async fn control_recovered(
        self,
        run: reyin_editor_core::screens::PackRunRef,
        control: PackRunAction,
    ) {
        let Some(h) = Apis::installed() else { return };
        match h.pack.pack_run_control(run, control).await {
            Ok(Some(_)) => {
                self.set_notice(None);
                self.load_recovered().await;
            }
            Ok(None) => self.set_notice(Some("Nothing was changed.")),
            Err(error) => self.set_notice(Some(failure_sentence(code_of(&error)))),
        }
    }

    async fn choose_file(mut self) {
        let Some(h) = Apis::installed() else { return };
        self.screen.write().file = FileLoad::Reading;
        let picked = match h.batch.pick_file(None).await {
            Ok(Some(p)) => p,
            Ok(None) => {
                self.screen.write().file = FileLoad::Empty;
                return;
            }
            Err(_) => {
                self.screen.write().file =
                    FileLoad::Failed("Reyin could not open the file window.");
                return;
            }
        };
        if let Some(old) = self.flow.peek().table() {
            h.batch.release_data(old);
        }
        match h
            .batch
            .read_data(picked.handle, ReadChoices::default())
            .await
        {
            Ok(summary) => {
                self.flow.write().set_table(summary.table);
                {
                    let mut s = self.screen.write();
                    s.header_confirmed = !summary.header_needs_confirmation;
                    s.file = FileLoad::Read(Box::new(summary.clone()));
                    s.shape = None;
                }
                // Rank the packs against the file: a single strong fit is chosen for the person;
                // a close one is shown and nothing is chosen.
                if let Ok(fits) = h.pack.rank_for(summary.table).await {
                    if self.flow.peek().pack().is_none()
                        && let Some(pack) = preselect(&fits)
                    {
                        self.flow.write().choose_pack(pack);
                        self.screen.write().chosen = Some(pack);
                    }
                    self.screen.write().fits = Some(fits);
                }
            }
            Err(_) => {
                self.screen.write().file =
                    FileLoad::Failed("Reyin could not read this file. Choose another one.");
            }
        }
    }

    async fn enter_match(mut self) {
        let Some(h) = Apis::installed() else { return };
        let (Some(pack), Some(table)) = (self.flow.peek().pack(), self.flow.peek().table()) else {
            return;
        };
        let printers = h
            .batch
            .list_printers(true, PageRequest::plan_rows(100))
            .await
            .map(|p| p.items().to_vec())
            .unwrap_or_default();
        let shape = h.pack.shape_check(pack, table).await.ok();
        let cards = h.pack.member_match(pack, table).await.unwrap_or_default();
        let roles = h.pack.printer_roles(pack).await.unwrap_or_default();
        let mut s = self.screen.write();
        s.printers = printers;
        s.shape = shape;
        s.cards = cards;
        s.roles = roles;
        s.step = PackStep::Match;
        drop(s);
        // The save panel of this step: how the columns would be saved (P-31 state 10).
        let basis = h
            .library
            .matching_basis(table)
            .await
            .unwrap_or(reyin_editor_core::screens::pack::library::MatchingBasis::ByPosition);
        self.screen.write().save_panel = Some(SavePanel {
            open: false,
            basis,
            saved: None,
        });
    }

    async fn enter_check(mut self) {
        let Some(h) = Apis::installed() else { return };
        let (Some(pack), Some(table)) = (self.flow.peek().pack(), self.flow.peek().table()) else {
            // A plan from the entry form has no table: its details are typed again.
            if self.flow.peek().entered() {
                let mut s = self.screen.write();
                s.step = PackStep::File;
                s.notice = Some(ENTRY_AGAIN_SENTENCE);
            }
            return;
        };
        self.begin_check(&h);
        let result = h.pack.plan_pack(PackRequest { pack, table }).await;
        self.show_plan(&h, result).await;
    }

    /// Check the labels of the details typed in the entry form. The form is made from the draft
    /// and moved to the host, which builds the table from its fields; the draft's own copy is
    /// wiped when the form unmounts at the check step.
    async fn enter_check_entered(mut self) {
        let Some(h) = Apis::installed() else { return };
        let Some(pack) = self.flow.peek().pack() else {
            return;
        };
        let Some(form) = self.entry.form() else {
            return;
        };
        if let Some(table) = self.flow.peek().table() {
            h.batch.release_data(table);
        }
        self.flow.write().set_entered();
        self.screen.write().file = FileLoad::Empty;
        self.begin_check(&h);
        let result = h.pack.plan_entered(pack, form).await;
        self.show_plan(&h, result).await;
    }

    /// The check step is entered: an old plan is let go and the screen waits.
    fn begin_check(mut self, h: &Apis) {
        if let Some(old) = self.flow.peek().plan() {
            h.pack.release_pack_plan(old);
        }
        let mut s = self.screen.write();
        s.step = PackStep::Check;
        s.load = CheckLoad::Planning;
        s.groups.clear();
        s.entries.clear();
        s.entry = None;
        s.drawing = DrawingLoad::None;
        s.draw_no += 1;
        s.problems.clear();
        s.group = None;
        s.sent = Sent::No;
        s.choices = Default::default();
    }

    /// What a plan call answered, on screen.
    async fn show_plan(
        mut self,
        h: &Apis,
        result: Result<reyin_editor_core::screens::pack::check::PackSummary, ApiError>,
    ) {
        match result {
            Ok(summary) => {
                self.flow.write().set_plan(summary.plan);
                let plan = summary.plan;
                self.screen.write().load = CheckLoad::Ready(Box::new(summary));
                let groups = h
                    .pack
                    .pack_groups(plan, 0, PageRequest::plan_rows(100))
                    .await
                    .map(|p| p.items().to_vec())
                    .unwrap_or_default();
                let first = groups.first().map(|g| g.group);
                let problems = h
                    .pack
                    .pack_problem_entries(plan, 0, PageRequest::plan_rows(100))
                    .await
                    .map(|p| p.items().to_vec())
                    .unwrap_or_default();
                {
                    let mut s = self.screen.write();
                    s.groups = groups;
                    s.problems = problems;
                    s.group = first;
                }
                if let Some(g) = first {
                    self.load_group(g).await;
                }
            }
            Err(error) => {
                let code = code_of(&error);
                self.screen.write().load = match code.and_then(PackLimit::of_code) {
                    Some(limit) => CheckLoad::Limit(limit),
                    None => CheckLoad::Failed(code),
                };
            }
        }
    }

    async fn load_group(mut self, group: reyin_editor_core::screens::pack::GroupRef) {
        let Some(h) = Apis::installed() else { return };
        let Some(plan) = self.flow.peek().plan() else {
            return;
        };
        if let Ok(page) = h
            .pack
            .pack_entries(plan, group, 0, PageRequest::plan_rows(100))
            .await
        {
            let mut s = self.screen.write();
            s.group = Some(group);
            s.entries = page.items().to_vec();
            // The entries are another list: an answer on its way is for the old one.
            s.entry = None;
            s.drawing = DrawingLoad::None;
            s.draw_no += 1;
        }
    }

    /// Select an entry and ask for its drawing. Only the newest request counts: an answer for an
    /// older one, for another entry or for another list is dropped. An entry that does not print is
    /// not asked for.
    async fn select_entry(mut self, number: u32) {
        let Some(h) = Apis::installed() else { return };
        let Some(plan) = self.flow.peek().plan() else {
            return;
        };
        let Some(ready) = self
            .screen
            .peek()
            .entries
            .iter()
            .find(|e| e.number == number)
            .map(|e| e.state == EntryStateView::Ready)
        else {
            return;
        };
        let draw_no = self.screen.peek().draw_no + 1;
        {
            let mut s = self.screen.write();
            s.entry = Some(number);
            s.draw_no = draw_no;
            s.drawing = if ready {
                DrawingLoad::Asking
            } else {
                DrawingLoad::Reason(DrawingReason::EntryNotPrinted)
            };
        }
        if !ready {
            return;
        }
        let answer = h.pack.entry_drawing(plan, number, draw_no).await;
        if self.screen.peek().draw_no != draw_no || self.screen.peek().entry != Some(number) {
            return;
        }
        let shown = match answer {
            Ok(DrawingAnswer::Drawn(drawing)) => DrawingLoad::Drawn(drawing),
            Ok(DrawingAnswer::Reason(reason)) => DrawingLoad::Reason(reason),
            // A newer request is on its way: this answer is not for the screen.
            Ok(DrawingAnswer::Stale) => return,
            Err(_) => DrawingLoad::Reason(DrawingReason::CouldNotDraw),
        };
        self.screen.write().drawing = shown;
    }

    async fn send(mut self, kind: SendKind) {
        let Some(h) = Apis::installed() else { return };
        let Some(plan) = self.flow.peek().plan() else {
            return;
        };
        let (summary, choices) = {
            let s = self.screen.peek();
            let CheckLoad::Ready(summary) = &s.load else {
                return;
            };
            ((**summary).clone(), s.choices)
        };
        // The same rule for both buttons; the host checks it again.
        let Ok(options) = can_send(&summary, choices) else {
            return;
        };
        let filled = !self.key.buffer.peek().is_empty();
        if key_gate(&summary, filled, kind).is_err() {
            return;
        }
        let result = match kind {
            SendKind::PrintNow if asks_for_key(&summary).is_some() => {
                // The key leaves the box by move: the box is empty from here on, whatever the
                // host answers, and the host wipes what it was given when the call ends.
                let key = self.key.take();
                h.pack.start_pack_with_key(plan, options, key).await
            }
            SendKind::PrintNow => h.pack.start_pack(plan, options).await,
            SendKind::AddToQueue => h.queue.queue_add_pack(plan, options).await,
        };
        match result {
            Ok(SendOutcome::Declined) => self.set_notice(Some("Nothing was sent.")),
            Ok(SendOutcome::Changed) => {
                self.set_notice(Some(CHANGED_SENTENCE));
                self.enter_check().await;
            }
            Ok(SendOutcome::Queued { created }) => {
                let mut s = self.screen.write();
                s.notice = None;
                s.sent = Sent::Queued { created };
            }
            Ok(SendOutcome::Started { run, created }) => {
                let view = h.pack.pack_run_status(run).await.ok();
                {
                    let mut s = self.screen.write();
                    s.notice = None;
                    s.sent = Sent::Running { created };
                    s.run = view;
                    s.run_ref = Some(run);
                }
                self.watch(run).await;
            }
            Err(error) => {
                let code = code_of(&error);
                self.screen.write().key_hint = if matches!(code, Some("key_refused")) {
                    PromptState::Refused
                } else {
                    PromptState::Empty
                };
                self.set_notice(Some(failure_sentence(code)));
            }
        }
    }

    /// Look at the run until it ends.
    async fn watch(mut self, run: reyin_editor_core::screens::PackRunRef) {
        let Some(h) = Apis::installed() else { return };
        loop {
            let phase = self.screen.peek().run.as_ref().map(|r| r.phase);
            if phase.is_none_or(PackRunPhase::ended) {
                return;
            }
            tokio::time::sleep(POLL).await;
            match h.pack.pack_run_status(run).await {
                Ok(view) => self.screen.write().run = Some(view),
                Err(_) => return,
            }
        }
    }

    async fn handle(mut self, event: PackEvent) {
        let Some(h) = Apis::installed() else { return };
        let step = self.screen.peek().step;
        // Back, or Escape, leaves an open library screen first.
        if matches!(event, PackEvent::Back) && self.screen.peek().library.is_some() {
            self.close_library(&h);
            return;
        }
        match event {
            PackEvent::Lib(event) => self.library(event).await,
            PackEvent::Back => {
                let previous = match step {
                    PackStep::Pack => return,
                    PackStep::File => PackStep::Pack,
                    PackStep::Match => PackStep::File,
                    // A plan from the entry form has no match step: back is the form.
                    PackStep::Check if self.flow.peek().entered() => PackStep::File,
                    PackStep::Check => PackStep::Match,
                    PackStep::Send => PackStep::Check,
                };
                self.screen.write().step = previous;
            }
            PackEvent::Goto(target) => {
                if target.number() < step.number() && self.flow.peek().can_enter(target) {
                    self.screen.write().step = target;
                }
            }
            PackEvent::Next => match step {
                PackStep::Pack if self.flow.peek().pack().is_some() => {
                    let mut s = self.screen.write();
                    s.step = PackStep::File;
                    s.notice = None;
                }
                PackStep::File if self.screen.peek().file != FileLoad::Empty => {
                    self.enter_match().await;
                }
                PackStep::Match if self.screen.peek().match_ready() => self.enter_check().await,
                PackStep::Check => self.screen.write().step = PackStep::Send,
                _ => {}
            },
            PackEvent::ChooseFile => self.choose_file().await,
            PackEvent::ConfirmHeader => self.screen.write().header_confirmed = true,
            PackEvent::PlanEntered => self.enter_check_entered().await,
            PackEvent::Cancel => {
                h.pack.cancel_pack_plan();
                h.batch.cancel_read();
            }
            PackEvent::SelectPack(i) => self.select_pack(i),
            PackEvent::StepPack(d) => {
                let (len, now) = {
                    let s = self.screen.peek();
                    (s.packs.len(), s.active_pack)
                };
                if len > 0 {
                    let next = match now {
                        None => 0,
                        Some(i) => (i as i64 + i64::from(d)).clamp(0, len as i64 - 1) as usize,
                    };
                    self.select_pack(next);
                }
            }
            PackEvent::BindRole(role, printer) => {
                if let Some(pack) = self.flow.peek().pack()
                    && let Ok(roles) = h.pack.bind_role(pack, role, printer).await
                {
                    self.screen.write().roles = roles;
                }
            }
            PackEvent::RememberToggle(on) => self.screen.write().choices.remember = on,
            PackEvent::ContinueRecovered(run) => {
                self.control_recovered(run, PackRunAction::Resume).await
            }
            PackEvent::StopRecovered(run) => {
                self.control_recovered(run, PackRunAction::Cancel).await
            }
            PackEvent::SelectGroup(g) => self.load_group(g).await,
            PackEvent::SelectEntry(n) => self.select_entry(n).await,
            PackEvent::StepGroup(d) => {
                let target = {
                    let s = self.screen.peek();
                    let at = s.groups.iter().position(|g| Some(g.group) == s.group);
                    let next = match at {
                        None => 0,
                        Some(i) => {
                            (i as i64 + i64::from(d)).clamp(0, s.groups.len() as i64 - 1) as usize
                        }
                    };
                    s.groups.get(next).map(|g| g.group)
                };
                if let Some(g) = target {
                    self.load_group(g).await;
                }
            }
            PackEvent::ValidOnly(on) => self.screen.write().choices.valid_only = on,
            PackEvent::CheckedPaper(on) => self.screen.write().choices.checked_paper = on,
            PackEvent::Send(kind) => self.send(kind).await,
            PackEvent::Run(action) => {
                let run = match self.screen.peek().sent {
                    Sent::Running { .. } => self.last_run(),
                    _ => None,
                };
                if let Some(run) = run {
                    match h.pack.pack_run_control(run, action).await {
                        Ok(Some(view)) => self.screen.write().run = Some(view),
                        Ok(None) => self.set_notice(Some("Nothing was changed.")),
                        Err(error) => self.set_notice(Some(failure_sentence(code_of(&error)))),
                    }
                    self.watch(run).await;
                }
            }
            PackEvent::CheckAgain => self.enter_check().await,
            PackEvent::KeyExpired => self.screen.write().key_hint = PromptState::Expired,
            PackEvent::Duplicate(name) => {
                let Some(pack) = self.flow.peek().pack() else {
                    return;
                };
                match h.pack.duplicate_pack(pack, &name).await {
                    Ok(_) => {
                        self.set_notice(None);
                        self.load_packs().await;
                    }
                    Err(error) => self.set_notice(Some(failure_sentence(code_of(&error)))),
                }
            }
        }
    }

    /// Leave the editor or the import; a held review is let go.
    fn close_library(mut self, h: &Apis) {
        let held = match &self.screen.peek().library {
            Some(LibraryScreen::Import(state)) => match &**state {
                reyin_editor_core::screens::pack::import::ImportState::Review(r) => Some(r.review),
                _ => None,
            },
            _ => None,
        };
        if let Some(review) = held {
            h.library.release_pack_review(review);
        }
        self.screen.write().library = None;
    }

    /// The calls of the library. Each one asks the host; the host opens the windows.
    async fn library(mut self, event: LibEvent) {
        use reyin_editor_core::screens::pack::import::{
            DeleteOutcome, ExportOutcome, ImportChoice, ImportOutcome, ImportState, PackFileOpened,
            PackFileProblem, RestoreOutcome,
        };
        use reyin_editor_core::screens::pack::library::{SaveMatching, SaveOutcome, SaveTarget};
        let Some(h) = Apis::installed() else { return };
        let row = |s: &Signal<PackScreen>, i: usize| s.peek().packs.get(i).cloned();
        match event {
            LibEvent::New => {
                let choices = h.library.template_choices().await.unwrap_or_default();
                let mut s = self.screen.write();
                s.notice = None;
                s.library = Some(LibraryScreen::Editor(Box::new(EditorScreen::new_pack(
                    choices,
                ))));
            }
            LibEvent::Edit(i) => {
                let Some(row) = row(&self.screen, i) else {
                    return;
                };
                match h.library.open_pack_for_edit(row.pack).await {
                    Ok(draft) => {
                        let choices = h.library.template_choices().await.unwrap_or_default();
                        let mut editor = EditorScreen::new_pack(choices);
                        editor.draft = draft;
                        editor.target = SaveTarget::Edit(row.pack);
                        let mut s = self.screen.write();
                        s.notice = None;
                        s.library = Some(LibraryScreen::Editor(Box::new(editor)));
                    }
                    Err(error) => self.set_notice(Some(failure_sentence(code_of(&error)))),
                }
            }
            LibEvent::Export(i) => {
                let Some(row) = row(&self.screen, i) else {
                    return;
                };
                match h.library.export_pack(row.pack).await {
                    Ok(ExportOutcome::Saved(_)) => {
                        self.set_notice(Some("The pack file is saved where you chose."));
                    }
                    Ok(ExportOutcome::Cancelled) => self.set_notice(Some("Nothing was written.")),
                    Err(error) => self.set_notice(Some(failure_sentence(code_of(&error)))),
                }
            }
            LibEvent::Delete(i) => {
                let Some(row) = row(&self.screen, i) else {
                    return;
                };
                match h.library.delete_pack(row.pack).await {
                    Ok(DeleteOutcome::Deleted) => {
                        self.set_notice(Some("The pack was deleted."));
                        if self.flow.peek().pack() == Some(row.pack) {
                            let mut flow = self.flow.write();
                            flow.clear();
                            drop(flow);
                            self.screen.write().chosen = None;
                        }
                        self.load_packs().await;
                    }
                    Ok(DeleteOutcome::Declined) => self.set_notice(Some("Nothing was changed.")),
                    Err(error) => self.set_notice(Some(failure_sentence(code_of(&error)))),
                }
            }
            LibEvent::Restore(i) => {
                let Some(row) = row(&self.screen, i) else {
                    return;
                };
                match h.library.restore_pack(row.pack).await {
                    Ok(RestoreOutcome::Restored) => {
                        self.set_notice(Some("The previous version of the pack is back."));
                        if self.flow.peek().pack() == Some(row.pack) {
                            let mut flow = self.flow.write();
                            flow.clear();
                            drop(flow);
                            self.screen.write().chosen = None;
                        }
                        self.load_packs().await;
                    }
                    Ok(RestoreOutcome::Declined) => self.set_notice(Some("Nothing was changed.")),
                    Ok(RestoreOutcome::NothingToRestore) => {
                        self.set_notice(Some("This pack has no previous version."));
                    }
                    Ok(RestoreOutcome::Changed) => {
                        self.set_notice(Some("The pack changed. Nothing was restored."));
                    }
                    Err(error) => self.set_notice(Some(failure_sentence(code_of(&error)))),
                }
            }
            LibEvent::EditorCheck(draft) => match h.library.check_pack_draft(*draft).await {
                Ok(problems) => {
                    if let Some(LibraryScreen::Editor(e)) = &mut self.screen.write().library {
                        e.problems = problems;
                        e.saved = false;
                    }
                }
                Err(error) => self.set_notice(Some(failure_sentence(code_of(&error)))),
            },
            LibEvent::EditorSave(draft) => {
                let target = match &self.screen.peek().library {
                    Some(LibraryScreen::Editor(e)) => e.target,
                    _ => return,
                };
                match h.library.save_pack(*draft, target).await {
                    Ok(SaveOutcome::Saved(_)) => {
                        {
                            let mut s = self.screen.write();
                            s.library = None;
                            s.notice = Some("The pack is saved. Nothing was printed.");
                        }
                        self.load_packs().await;
                    }
                    Ok(SaveOutcome::Problems(problems)) => {
                        if let Some(LibraryScreen::Editor(e)) = &mut self.screen.write().library {
                            e.problems = problems;
                            e.saved = false;
                        }
                    }
                    Err(error) => self.set_notice(Some(failure_sentence(code_of(&error)))),
                }
            }
            LibEvent::EditorClose => self.screen.write().library = None,
            LibEvent::Import => {
                let mut s = self.screen.write();
                s.notice = None;
                s.library = Some(LibraryScreen::Import(Box::new(ImportState::Idle)));
            }
            LibEvent::ImportChoose => {
                self.close_review(&h);
                self.set_import(ImportState::Reading);
                let state = match h.library.pick_pack_file(None).await {
                    Ok(None) => ImportState::Idle,
                    Ok(Some(picked)) => match h.library.open_pack_file(picked.handle).await {
                        Ok(PackFileOpened::Ready(review)) => ImportState::Review(review),
                        Ok(PackFileOpened::Problem(problem)) => ImportState::Problem(problem),
                        Err(_) => ImportState::Problem(PackFileProblem::Unreadable),
                    },
                    Err(error) => {
                        self.set_import(ImportState::Idle);
                        self.set_notice(Some(failure_sentence(code_of(&error))));
                        return;
                    }
                };
                self.set_import(state);
            }
            LibEvent::ImportConfirm | LibEvent::ImportCancel => {
                let review = match &self.screen.peek().library {
                    Some(LibraryScreen::Import(state)) => match &**state {
                        ImportState::Review(r) => r.review,
                        _ => return,
                    },
                    _ => return,
                };
                let choice = if matches!(event, LibEvent::ImportConfirm) {
                    ImportChoice::KeepBoth
                } else {
                    ImportChoice::Cancel
                };
                match h.library.approve_pack_import(review, choice).await {
                    Ok(ImportOutcome::Imported { done, .. }) => {
                        self.set_import(ImportState::Done(done));
                        self.load_packs().await;
                    }
                    Ok(ImportOutcome::Declined) => self.set_import(ImportState::Declined),
                    Ok(ImportOutcome::Changed) => {
                        self.set_import(ImportState::Problem(PackFileProblem::Changed));
                    }
                    Ok(ImportOutcome::Problem(problem)) => {
                        self.set_import(ImportState::Problem(problem));
                    }
                    Err(error) => self.set_notice(Some(failure_sentence(code_of(&error)))),
                }
            }
            LibEvent::ImportClose => self.close_library(&h),
            LibEvent::SavePanelOpen => {
                if let Some(panel) = &mut self.screen.write().save_panel {
                    panel.open = true;
                    panel.saved = None;
                }
            }
            LibEvent::SavePanelClose => {
                if let Some(panel) = &mut self.screen.write().save_panel {
                    panel.open = false;
                }
            }
            LibEvent::SavePanelSave(name) => {
                let (Some(pack), Some(table)) = (self.flow.peek().pack(), self.flow.peek().table())
                else {
                    return;
                };
                match h
                    .library
                    .save_pack_matching(pack, table, SaveMatching { name })
                    .await
                {
                    Ok(saved) => {
                        if let Some(panel) = &mut self.screen.write().save_panel {
                            panel.open = false;
                            panel.saved = Some(saved.name);
                        }
                        self.set_notice(None);
                        self.load_packs().await;
                    }
                    Err(error) => self.set_notice(Some(failure_sentence(code_of(&error)))),
                }
            }
        }
    }

    fn set_import(mut self, state: reyin_editor_core::screens::pack::import::ImportState) {
        self.screen.write().library = Some(LibraryScreen::Import(Box::new(state)));
    }

    fn close_review(self, h: &Apis) {
        if let Some(LibraryScreen::Import(state)) = &self.screen.peek().library
            && let reyin_editor_core::screens::pack::import::ImportState::Review(r) = &**state
        {
            h.library.release_pack_review(r.review);
        }
    }

    fn last_run(self) -> Option<reyin_editor_core::screens::PackRunRef> {
        self.screen.peek().run_ref
    }

    fn select_pack(mut self, i: usize) {
        let row = self.screen.peek().packs.get(i).cloned();
        let Some(row) = row else { return };
        let mut s = self.screen.write();
        s.active_pack = Some(i);
        if row.state == reyin_editor_core::screens::pack::list::PackRowState::Ready {
            s.chosen = Some(row.pack);
            drop(s);
            self.flow.write().choose_pack(row.pack);
        }
    }
}

/// The pack flow: the workspace of the Batch screen's second entry.
#[component]
pub(crate) fn PackWorkspace() -> Element {
    let screen = use_signal(PackScreen::new);
    let flow = use_signal(PackFlow::default);
    let key = KeyBuffer::new(
        use_signal(reyin_editor_core::screens::pack::key::SecretInput::new),
        use_signal(|| 0_u32),
    );
    use_context_provider(|| key);
    let entry = EntryBuffer::new(
        use_signal(reyin_editor_core::screens::pack::entry::EntryDraft::new),
        use_signal(|| [0_u32; 4]),
    );
    use_context_provider(|| entry);
    let ctx = Ctx {
        screen,
        flow,
        key,
        entry,
    };
    // The 390 px layout (state 13 and the entry cards) follows the window, as the drawer does.
    let mode = crate::layout::use_layout();
    use_effect(move || {
        let narrow = mode().narrow_screens();
        if screen.peek().narrow != narrow {
            let mut screen = screen;
            screen.write().narrow = narrow;
        }
    });
    use_hook(move || {
        spawn(async move {
            ctx.load_packs().await;
            ctx.load_recovered().await;
        });
    });
    use_drop(move || {
        // Leaving the workspace wipes the key and the typed fields.
        key.wipe();
        entry.wipe();
        if let Some(h) = Apis::installed() {
            if let Some(plan) = flow.peek().plan() {
                h.pack.release_pack_plan(plan);
            }
            if let Some(table) = flow.peek().table() {
                h.batch.release_data(table);
            }
            h.batch.release_engine();
        }
    });
    rsx! {
        PackView {
            screen: screen(),
            on_event: move |event| {
                spawn(async move {
                    ctx.handle(event).await;
                    // Looking at the queue lets the engine go once it is empty.
                    if let Some(h) = Apis::installed() {
                        let _ = h.queue.queue_len().await;
                    }
                });
            },
        }
    }
}

/// Tests of the drawing of the selected entry in the controller: a new check or
/// a new list of entries clears the selection and the drawing, and an answer that is stale, for
/// an entry that does not print, or refused is never shown as a picture. The controller is driven
/// directly. The fake answers at once, so a request cannot be overtaken while it waits here; that
/// race is covered where the ticket is held (`host/pack_drawing_tests.rs`).
#[cfg(test)]
mod drawing_tests {
    use super::{Apis, Ctx, EntryBuffer, KeyBuffer};
    use crate::host::{self, Host};
    use crate::screens::pack::PackScreen;
    use dioxus::prelude::*;
    use reyin_editor_core::screens::TableHandle;
    use reyin_editor_core::screens::batch::preview_step::{
        DrawingAnswer, DrawingLoad, DrawingReason,
    };
    use reyin_editor_core::screens::fakes::{FakeAutomationApi, FakeBatchApi};
    use reyin_editor_core::screens::pack::PackFlow;
    use reyin_editor_core::screens::pack::api::{GroupRef, PackRef};
    use reyin_editor_core::screens::pack::check::{CheckLoad, EntryStateView};
    use reyin_editor_core::screens::pack::fakes::{FakePackApi, PackCall};
    use std::cell::Cell;
    use std::rc::Rc;

    thread_local! {
        /// The controller of the last `probe`, so a test can drive it.
        static CTX: Cell<Option<Ctx>> = const { Cell::new(None) };
    }

    /// The signals of the workspace and nothing else.
    fn probe() -> Element {
        let screen = use_signal(PackScreen::new);
        let flow = use_signal(PackFlow::default);
        let key = KeyBuffer::new(
            use_signal(reyin_editor_core::screens::pack::key::SecretInput::new),
            use_signal(|| 0_u32),
        );
        let entry = EntryBuffer::new(
            use_signal(reyin_editor_core::screens::pack::entry::EntryDraft::new),
            use_signal(|| [0_u32; 4]),
        );
        CTX.with(|c| {
            c.set(Some(Ctx {
                screen,
                flow,
                key,
                entry,
            }));
        });
        rsx! {}
    }

    /// The fakes installed, and a controller whose flow holds a pack and a table.
    fn setup() -> (VirtualDom, Ctx, Rc<FakePackApi>) {
        let fake = Rc::new(FakePackApi::new());
        host::install(Host {
            batch: Rc::new(FakeBatchApi::new()),
            automation: Rc::new(FakeAutomationApi::new()),
        });
        host::install_packs(host::PackHostApis {
            pack: fake.clone(),
            queue: fake.clone(),
            library: Rc::new(
                reyin_editor_core::screens::pack::fakes_library::FakePackLibraryApi::new(),
            ),
        });
        let mut dom = VirtualDom::new(probe);
        dom.rebuild_in_place();
        let mut ctx = CTX.with(Cell::take).expect("the probe ran");
        dom.in_runtime(|| {
            ctx.flow.write().choose_pack(PackRef::issue(1));
            ctx.flow.write().set_table(TableHandle::issue(1));
        });
        (dom, ctx, fake)
    }

    /// Run `future` to its end inside the dom's runtime (the controller writes signals).
    fn drive<F: std::future::Future>(dom: &VirtualDom, future: F) -> F::Output {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        dom.in_runtime(|| rt.block_on(future))
    }

    fn screen_of(dom: &VirtualDom, ctx: Ctx) -> PackScreen {
        dom.in_runtime(|| PackScreen::clone(&ctx.screen.peek()))
    }

    /// The entry and draw numbers the fake was asked for, in order.
    fn asked(fake: &FakePackApi) -> Vec<(u32, u64)> {
        fake.log
            .borrow()
            .iter()
            .filter_map(|c| match c {
                PackCall::EntryDrawing(entry, draw) => Some((*entry, *draw)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_new_check_clears_the_selected_entry_and_its_drawing() {
        let (dom, ctx, fake) = setup();
        drive(&dom, ctx.enter_check());
        let checked = screen_of(&dom, ctx);
        assert!(matches!(checked.load, CheckLoad::Ready(_)));
        assert_eq!(checked.entries.len(), 2, "the fake lists two entries");
        assert!(matches!(checked.drawing, DrawingLoad::None));
        assert_eq!(checked.entry, None);

        drive(&dom, ctx.select_entry(1));
        let shown = screen_of(&dom, ctx);
        assert_eq!(shown.entry, Some(1));
        assert!(matches!(shown.drawing, DrawingLoad::Drawn(_)));
        assert_eq!(asked(&fake), vec![(1, shown.draw_no)]);

        // "Check again": the whole path, ending on the new list.
        drive(&dom, ctx.enter_check());
        let again = screen_of(&dom, ctx);
        assert_eq!(again.entry, None, "the selection is not carried over");
        assert!(
            matches!(again.drawing, DrawingLoad::None),
            "the picture is not carried over"
        );
        assert!(again.draw_no > shown.draw_no, "an answer on its way is old");
        assert!(matches!(again.load, CheckLoad::Ready(_)));
        host::uninstall();
    }

    #[test]
    fn the_start_of_a_check_clears_the_drawing_before_the_plan_answers() {
        // `begin_check` is what the screen shows while the new plan is made: no entries, no
        // selection, no picture, and a later draw number.
        let (dom, ctx, _fake) = setup();
        drive(&dom, ctx.enter_check());
        drive(&dom, ctx.select_entry(1));
        let shown = screen_of(&dom, ctx);
        assert!(matches!(shown.drawing, DrawingLoad::Drawn(_)));

        let h = Apis::installed().expect("the fakes are installed");
        dom.in_runtime(|| ctx.begin_check(&h));
        let waiting = screen_of(&dom, ctx);
        assert!(matches!(waiting.load, CheckLoad::Planning));
        assert!(waiting.entries.is_empty() && waiting.groups.is_empty());
        assert_eq!(waiting.entry, None);
        assert!(matches!(waiting.drawing, DrawingLoad::None));
        assert!(waiting.draw_no > shown.draw_no);
        host::uninstall();
    }

    #[test]
    fn another_list_of_entries_clears_the_selection_and_the_drawing() {
        let (dom, ctx, _fake) = setup();
        drive(&dom, ctx.enter_check());
        drive(&dom, ctx.select_entry(1));
        let shown = screen_of(&dom, ctx);
        assert!(matches!(shown.drawing, DrawingLoad::Drawn(_)));
        drive(&dom, ctx.load_group(GroupRef::issue(1)));
        let other = screen_of(&dom, ctx);
        assert_eq!(other.entry, None);
        assert!(matches!(other.drawing, DrawingLoad::None));
        assert!(other.draw_no > shown.draw_no);
        host::uninstall();
    }

    #[test]
    fn a_stale_answer_is_not_shown_and_an_entry_that_does_not_print_is_not_asked_for() {
        let (dom, ctx, fake) = setup();
        drive(&dom, ctx.enter_check());

        // The host says a newer request has taken over: the screen keeps waiting for that one.
        *fake.drawing.borrow_mut() = Some(DrawingAnswer::Stale);
        drive(&dom, ctx.select_entry(1));
        let waiting = screen_of(&dom, ctx);
        assert_eq!(waiting.entry, Some(1));
        assert!(
            matches!(waiting.drawing, DrawingLoad::Asking),
            "a stale answer is dropped, not shown"
        );
        *fake.drawing.borrow_mut() = None;

        // A left-out entry gets its sentence at once and the host is never asked.
        let before = asked(&fake).len();
        drive(&dom, ctx.select_entry(2));
        let skipped = screen_of(&dom, ctx);
        assert_eq!(skipped.entry, Some(2));
        assert!(matches!(
            skipped.drawing,
            DrawingLoad::Reason(DrawingReason::EntryNotPrinted)
        ));
        assert_eq!(asked(&fake).len(), before, "entry 2 was not asked for");

        // Each ask carries a later number than the one before: the host's "newest wins" needs it.
        drive(&dom, ctx.select_entry(1));
        drive(&dom, ctx.select_entry(1));
        let numbers: Vec<u64> = asked(&fake).iter().map(|(_, n)| *n).collect();
        assert!(numbers.windows(2).all(|w| w[0] < w[1]), "{numbers:?}");
        let last = screen_of(&dom, ctx);
        assert_eq!(Some(&last.draw_no), numbers.last());
        assert!(matches!(last.drawing, DrawingLoad::Drawn(_)));
        host::uninstall();
    }

    #[test]
    fn a_refused_answer_is_one_fixed_sentence_and_an_unknown_entry_changes_nothing() {
        let (dom, mut ctx, _fake) = setup();
        drive(&dom, ctx.enter_check());
        // An entry the screen lists but the host does not know: the host refuses it.
        dom.in_runtime(|| {
            let mut unknown = ctx.screen.peek().entries[0].clone();
            unknown.number = 77;
            unknown.state = EntryStateView::Ready;
            ctx.screen.write().entries.push(unknown);
        });
        drive(&dom, ctx.select_entry(77));
        let refused = screen_of(&dom, ctx);
        assert_eq!(refused.entry, Some(77));
        assert!(matches!(
            refused.drawing,
            DrawingLoad::Reason(DrawingReason::CouldNotDraw)
        ));
        // A number that is not in the list at all is not a selection.
        drive(&dom, ctx.select_entry(9_999));
        let same = screen_of(&dom, ctx);
        assert_eq!(same.entry, Some(77));
        assert_eq!(same.draw_no, refused.draw_no);
        host::uninstall();
    }
}
