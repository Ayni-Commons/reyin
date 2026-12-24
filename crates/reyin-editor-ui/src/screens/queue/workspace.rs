//! The controller of the drawer's "Batches and packs" list: it owns the screen, reads the queue
//! through [`QueueApi`] and turns [`QueueEvent`]s into calls. It prints nothing itself: Print all
//! and Continue are asks, and the host asks the person in a window of the operating system.
//!
//! The queue is read again on a timer ([`next_poll_delay`]) and after every action of its own; the
//! engine's event stream is not trusted. Nothing is shown before the first read, and a host that is
//! not installed draws nothing (the drawer is then exactly the web drawer).

use super::{OpenRun, QueueEvent, QueueScreen, QueueSection, act, failure_sentence};
use crate::host;
use dioxus::prelude::*;
use reyin_editor_core::screens::queue::{DrawerState, QUEUE_PAGE, next_poll_delay};
use reyin_editor_core::screens::{ApiError, PageRequest};

/// How many items the toolbar counts (set by the poller, read by the Queue button).
pub(crate) static CORE_COUNT: GlobalSignal<u32> = Signal::global(|| 0);

/// Whether the packs' list is printing (the editor's own Print all waits).
pub(crate) static CORE_PRINTING: GlobalSignal<bool> = Signal::global(|| false);

/// Whether the host's queue is sending now (an item printing, or a release in flight). The Print
/// screen's one-sender guard reads it before it starts a single label; the check itself stays the
/// host's `queue_sending`.
pub(crate) static CORE_SENDING: GlobalSignal<bool> = Signal::global(|| false);

#[derive(Clone, Copy)]
struct Ctx {
    screen: Signal<QueueScreen>,
    run_request: Signal<u64>,
}

impl Ctx {
    fn next_run_request(mut self) -> u64 {
        let request = self.run_request.peek().wrapping_add(1);
        self.run_request.set(request);
        request
    }

    fn show_run(mut self, request: u64, open: OpenRun) {
        if *self.run_request.peek() == request {
            self.screen.write().open = Some(open);
        }
    }

    async fn refresh(mut self) {
        let Some(apis) = host::installed_packs() else {
            return;
        };
        let queue = apis.queue;
        let page = PageRequest::new(QUEUE_PAGE, QUEUE_PAGE);
        // One read of the engine: the list, the groups and the totals agree.
        match queue.queue_view(page).await {
            Ok(view) => {
                *CORE_COUNT.write() = view.totals.items;
                let printing = DrawerState::of(&view).printing();
                *CORE_PRINTING.write() = printing;
                if printing {
                    *CORE_SENDING.write() = true;
                }
                let mut s = self.screen.write();
                s.active = s.active.min(view.items.len().saturating_sub(1));
                s.view = view;
                s.loaded = true;
            }
            Err(error) => {
                let mut s = self.screen.write();
                s.notice = Some(failure_sentence(&error));
                s.loaded = true;
            }
        }
        self.refresh_open().await;
    }

    async fn refresh_open(mut self) {
        let Some(apis) = host::installed_packs() else {
            return;
        };
        let request = *self.run_request.peek();
        let item = {
            let screen = self.screen.peek();
            let Some(open) = &screen.open else {
                return;
            };
            if !screen
                .view
                .items
                .iter()
                .any(|entry| entry.item == open.item)
            {
                drop(screen);
                self.screen.write().open = None;
                return;
            }
            open.item
        };
        if let Ok(run) = apis.queue.queue_open(item).await
            && let Ok(view) = apis.pack.pack_run_status(run).await
            && self
                .screen
                .peek()
                .open
                .as_ref()
                .is_some_and(|open| open.item == item)
        {
            self.show_run(request, OpenRun { item, view });
        }
    }

    fn set_notice(mut self, notice: Option<&'static str>) {
        self.screen.write().notice = notice;
    }

    async fn handle(mut self, event: QueueEvent) {
        let Some(apis) = host::installed_packs() else {
            return;
        };
        let queue = apis.queue.clone();
        let result: Result<Option<&'static str>, ApiError> = match event {
            QueueEvent::Checked(on) => {
                self.screen.write().checked_paper = on;
                return;
            }
            QueueEvent::Step(0) => {
                let item = {
                    let s = self.screen.peek();
                    s.view
                        .items
                        .get(s.active)
                        .filter(|i| i.can_open())
                        .map(|i| i.item)
                };
                match item {
                    Some(item) => self.open(item).await,
                    None => Ok(None),
                }
            }
            QueueEvent::Step(by) => {
                let mut s = self.screen.write();
                let last = s.view.items.len().saturating_sub(1);
                let next = i64::try_from(s.active).unwrap_or(0) + i64::from(by);
                s.active = usize::try_from(next.max(0)).unwrap_or(0).min(last);
                return;
            }
            QueueEvent::CloseRun => {
                self.next_run_request();
                self.screen.write().open = None;
                return;
            }
            QueueEvent::Open(item) => self.open(item).await,
            QueueEvent::Run(item, action) => match queue.queue_open(item).await {
                Ok(run) => apis
                    .pack
                    .pack_run_control(run, action)
                    .await
                    .map(|done| done.is_none().then_some("Nothing was changed.")),
                Err(e) => Err(e),
            },
            action => {
                let (view, checked) = {
                    let s = self.screen.peek();
                    (s.view.clone(), s.checked_paper)
                };
                match act(&*queue, &action, &view, checked).await {
                    Some(result) => result,
                    None => return,
                }
            }
        };
        match result {
            Ok(notice) => self.set_notice(notice),
            Err(error) => self.set_notice(Some(failure_sentence(&error))),
        }
        self.refresh().await;
    }

    async fn open(
        self,
        item: reyin_editor_core::screens::queue::QueueItemRef,
    ) -> Result<Option<&'static str>, ApiError> {
        let Some(apis) = host::installed_packs() else {
            return Ok(None);
        };
        let request = self.next_run_request();
        let result = match apis.queue.queue_open(item).await {
            Ok(run) => apis.pack.pack_run_status(run).await,
            Err(error) => Err(error),
        };
        if *self.run_request.peek() == request {
            self.show_run(
                request,
                OpenRun {
                    item,
                    view: result?,
                },
            );
        }
        Ok(None)
    }
}

/// The section as the drawer mounts it. Without a host it draws nothing.
#[component]
pub(crate) fn CoreQueueSection() -> Element {
    if host::installed_packs().is_none() {
        return rsx! {};
    }
    let mode = crate::layout::use_layout();
    let mut screen = use_signal(QueueScreen::default);
    let ctx = Ctx {
        screen,
        run_request: use_signal(|| 0),
    };
    // Read now, then on the timer; an empty queue is looked at again when an item arrives.
    use_hook(move || {
        spawn(async move {
            loop {
                ctx.refresh().await;
                let state = DrawerState::of(&ctx.screen.peek().view);
                match next_poll_delay(state) {
                    Some(delay) => tokio::time::sleep(delay).await,
                    // Empty: look again when the toolbar's count says an item arrived (a pack
                    // added elsewhere while the drawer is open).
                    None => loop {
                        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                        if *CORE_COUNT.peek() > 0 {
                            break;
                        }
                    },
                }
            }
        });
    });
    use_effect(move || {
        let narrow = mode().narrow_screens();
        if screen.peek().narrow != narrow {
            screen.write().narrow = narrow;
        }
    });
    use_drop(move || {
        // The flag is read only while the drawer is open: the next open reads it afresh.
        *CORE_PRINTING.write() = false;
        // Looking at the queue lets the engine go once it is empty. Never while it prints or holds
        // something only the engine's memory keeps (a secret item has no record on disk): tearing
        // the manager down then would lose the item or print part of it twice.
        if screen.peek().may_release_engine()
            && let Some(h) = host::installed()
        {
            h.batch.release_engine();
        }
    });
    let current = screen();
    if !current.loaded {
        return rsx! {};
    }
    rsx! {
        QueueSection {
            screen: current,
            on_event: move |event| {
                spawn(async move { ctx.handle(event).await });
            },
        }
    }
}

/// Keeps the toolbar's count of the packs' queue current while the app runs: the count is the one
/// `queue_len` gives, which builds the engine only for the first count after a start.
pub(crate) async fn count_loop() {
    loop {
        if let Some(apis) = host::installed_packs() {
            if let Ok(n) = apis.queue.queue_len().await
                && *CORE_COUNT.peek() != n
            {
                *CORE_COUNT.write() = n;
            }
            if let Ok(sending) = apis.queue.queue_sending().await
                && *CORE_SENDING.peek() != sending
            {
                *CORE_SENDING.write() = sending;
            }
        }
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screens::queue::tests::install_fakes;
    use reyin_editor_core::screens::ApiErrorKind;
    use reyin_editor_core::screens::pack::send::PackRunAction;
    use reyin_editor_core::screens::queue::fakes::{FakeQueueApi, QueueCall};
    use reyin_editor_core::screens::queue::{QueueApi, QueueItemRef};
    use std::rc::Rc;

    #[test]
    fn a_copies_change_below_the_sent_copies_says_what_to_choose() {
        let error = ApiError::new(ApiErrorKind::Refused).with_code("copies_below_sent");
        assert_eq!(
            failure_sentence(&error),
            "More copies were already sent than that. Choose at least the number already sent."
        );
    }

    #[test]
    fn moving_an_open_run_preserves_its_identity_and_removing_it_closes_the_panel() {
        let queue = Rc::new(FakeQueueApi::new());
        install_fakes(queue.clone());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime");
        let mut dom = VirtualDom::new(|| rsx! {});
        dom.rebuild_in_place();
        dom.in_scope(ScopeId::ROOT, || {
            let ctx = Ctx {
                screen: Signal::new(QueueScreen::default()),
                run_request: Signal::new(0),
            };
            runtime.block_on(async {
                let item = QueueItemRef::issue(1);
                ctx.refresh().await;
                ctx.handle(QueueEvent::Open(item)).await;
                queue.queue_move(item, None).await.expect("move");
                queue.log.borrow_mut().clear();
                ctx.refresh().await;
                assert_eq!(
                    ctx.screen.peek().open.as_ref().expect("open run").item,
                    item
                );
                assert_eq!(ctx.screen.peek().view.items[2].number, 3);
                ctx.handle(QueueEvent::Run(item, PackRunAction::Pause))
                    .await;
                assert_eq!(
                    queue.log.borrow().as_slice(),
                    &[
                        QueueCall::Open(item),
                        QueueCall::Open(item),
                        QueueCall::Open(item)
                    ]
                );

                queue.queue_remove(item).await.expect("remove");
                queue.log.borrow_mut().clear();
                ctx.refresh().await;
                assert!(ctx.screen.peek().open.is_none());
                assert!(queue.log.borrow().is_empty());
            });
        });
        host::uninstall();
    }

    #[test]
    fn stale_run_reads_cannot_replace_the_latest_selection_or_reopen_a_closed_panel() {
        use reyin_editor_core::screens::display_text;
        use reyin_editor_core::screens::pack::send::{PackRunPhase, PackRunView};

        let mut dom = VirtualDom::new(|| rsx! {});
        dom.rebuild_in_place();
        dom.in_scope(ScopeId::ROOT, || {
            let ctx = Ctx {
                screen: Signal::new(QueueScreen::default()),
                run_request: Signal::new(0),
            };
            let run = |id| OpenRun {
                item: QueueItemRef::issue(id),
                view: PackRunView {
                    title: display_text("Order pack", 80),
                    phase: PackRunPhase::Paused,
                    total: 3,
                    done: 0,
                    failed: 0,
                },
            };
            let original = ctx.next_run_request();
            let latest = ctx.next_run_request();
            ctx.show_run(latest, run(2));
            ctx.show_run(original, run(1));
            assert_eq!(ctx.screen.peek().open, Some(run(2)));

            let mut screen = ctx.screen;
            ctx.next_run_request();
            screen.write().open = None;
            ctx.show_run(latest, run(2));
            assert!(ctx.screen.peek().open.is_none());
        });
    }
}
