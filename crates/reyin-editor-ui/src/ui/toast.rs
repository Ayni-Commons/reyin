//! Toast and live-region host. One toast is
//! visible at a time and the rest queue; success toasts dismiss after five
//! seconds and toasts with an action (Undo) after eight (hover/focus pauses the
//! timer; Escape closes it while focus is on it), error toasts persist until they are
//! closed. Toasts never take focus: success is role=status and error is role=alert.

use super::icons::{Alert, Check, Close, Info};
use dioxus::prelude::*;

/// The kind of a toast; it decides the role, the icon and the lifetime.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ToastKind {
    Success,
    Info,
    Warning,
    Error,
}

impl ToastKind {
    /// The ARIA role: errors interrupt, everything else is polite.
    pub(crate) fn role(self) -> &'static str {
        if self == Self::Error {
            "alert"
        } else {
            "status"
        }
    }

    /// The CSS modifier.
    pub(crate) fn class(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Info => "info",
            Self::Warning => "warning",
            Self::Error => "error",
        }
    }

    /// Whether the toast stays until the user closes it.
    pub(crate) fn persists(self) -> bool {
        self == Self::Error
    }
}

/// One queued toast.
#[derive(Clone)]
pub(crate) struct Toast {
    pub(crate) id: u64,
    pub(crate) kind: ToastKind,
    pub(crate) message: String,
    pub(crate) action_label: Option<&'static str>,
    pub(crate) on_action: Option<EventHandler<()>>,
}

/// The queue, oldest first. The newest toast is the visible one.
static TOASTS: GlobalSignal<Vec<Toast>> = Signal::global(Vec::new);
static NEXT_ID: GlobalSignal<u64> = Signal::global(|| 1);

/// The visible toast: the newest one; older ones wait behind it.
pub(crate) fn visible(queue: &[Toast]) -> Option<&Toast> {
    queue.last()
}

/// How many toasts are waiting behind the visible one.
pub(crate) fn queued(queue: &[Toast]) -> usize {
    queue.len().saturating_sub(1)
}

/// Push a toast and return its id.
pub(crate) fn push(kind: ToastKind, message: impl Into<String>) -> u64 {
    push_with_action(kind, message, None, None)
}

/// Push a toast with an optional action button (Undo and the like).
pub(crate) fn push_with_action(
    kind: ToastKind,
    message: impl Into<String>,
    action_label: Option<&'static str>,
    on_action: Option<EventHandler<()>>,
) -> u64 {
    let id = *NEXT_ID.peek();
    *NEXT_ID.write() = id + 1;
    let mut queue = TOASTS.write();
    queue.push(Toast {
        id,
        kind,
        message: message.into(),
        action_label,
        on_action,
    });
    // Never grow without bound if a screen reports the same failure in a loop.
    if queue.len() > 8 {
        queue.remove(0);
    }
    id
}

/// Close a toast by id.
pub(crate) fn dismiss(id: u64) {
    TOASTS.write().retain(|toast| toast.id != id);
}

/// Close every toast that offers an action: starting a print or a queue job makes
/// an earlier Undo offer stale.
pub(crate) fn dismiss_actions() {
    if TOASTS.peek().iter().any(|toast| toast.on_action.is_some()) {
        TOASTS.write().retain(|toast| toast.on_action.is_none());
    }
}

/// The test hook: empty the queue between cases.
#[cfg(test)]
pub(crate) fn clear() {
    TOASTS.write().clear();
}

/// How long a toast of `kind` stays visible on its own. Errors persist until the
/// user closes them; everything else auto-dismisses.
pub(crate) fn auto_dismiss_after_ms(kind: ToastKind) -> Option<u32> {
    if kind.persists() { None } else { Some(5_000) }
}

/// How long a toast with an action stays: longer than a plain one so the
/// action can be reached, but never forever.
const ACTION_DISMISS_MS: u32 = 8_000;

/// [`auto_dismiss_after_ms`] for a whole toast: a toast with an action waits
/// longer, and an error still persists.
pub(crate) fn auto_dismiss_for(toast: &Toast) -> Option<u32> {
    let after_ms = auto_dismiss_after_ms(toast.kind)?;
    Some(if toast.on_action.is_some() {
        ACTION_DISMISS_MS
    } else {
        after_ms
    })
}

/// The script that starts one dismissal timer for toast `id`. It first ends any
/// timer already running for that id, and its promise ends when the timer fires
/// or is cleared, so no script is left waiting.
fn schedule_script(id: u64, after_ms: u32) -> String {
    format!(
        "window.__reyinToasts = window.__reyinToasts || {{}};
const old = window.__reyinToasts[{id}];
if (old) {{ clearTimeout(old.handle); old.done(); }}
await new Promise((done) => {{
  const handle = setTimeout(() => {{ delete window.__reyinToasts[{id}]; dioxus.send({id}); done(); }}, {after_ms});
  window.__reyinToasts[{id}] = {{ handle, done }};
}});"
    )
}

/// The script that clears the timer of toast `id` and ends its promise.
fn pause_script(id: u64) -> String {
    format!(
        "const timer = window.__reyinToasts && window.__reyinToasts[{id}];
if (timer) {{ clearTimeout(timer.handle); delete window.__reyinToasts[{id}]; timer.done(); }}"
    )
}

fn schedule_dismiss(id: u64, after_ms: u32) {
    // No timer starts while the pointer or focus is on the toast: its leave or
    // focus-out starts one. Checked again in the task, which runs a little later.
    if held(*HOLD.peek()) {
        return;
    }
    let script = schedule_script(id, after_ms);
    spawn(async move {
        if held(*HOLD.peek()) {
            return;
        }
        let mut eval = document::eval(&script);
        if let Ok(id) = eval.recv::<u64>().await {
            dismiss(id);
        }
    });
}

/// Whether the pointer is over the toast region, and whether focus is inside it.
static HOLD: GlobalSignal<(bool, bool)> = Signal::global(|| (false, false));

/// A timer may run only while neither the pointer nor focus is on the toast.
fn held(hold: (bool, bool)) -> bool {
    hold.0 || hold.1
}

/// Stop a toast's timer while the pointer or focus is on it.
pub(crate) fn pause(id: u64) {
    let _ = document::eval(&pause_script(id));
}

/// Restart the dismissal timer after hover/focus leaves, so a paused toast is
/// still read and then closes. Only the visible toast has a timer, and none
/// starts while the pointer or focus is still on it.
pub(crate) fn resume(id: u64) {
    let toast = TOASTS.peek().iter().find(|toast| toast.id == id).cloned();
    if let Some(after_ms) = toast.as_ref().and_then(auto_dismiss_for) {
        schedule_dismiss(id, after_ms);
    }
}

/// Close the visible toast (Escape).
fn dismiss_visible() {
    let id = TOASTS.peek().last().map(|toast| toast.id);
    if let Some(id) = id {
        dismiss(id);
    }
}

fn kind_icon(kind: ToastKind) -> Element {
    match kind {
        ToastKind::Success => rsx! { Check {} },
        ToastKind::Info => rsx! { Info {} },
        ToastKind::Warning | ToastKind::Error => rsx! { Alert {} },
    }
}

/// The one mounted toast region; place it once in the shell. The region element
/// is persistent (stable for assistive technology) but is not itself a live
/// region: the visible toast carries role=status or role=alert, so live regions
/// are never nested. A toast's timer starts when it becomes visible, so a
/// queued success cannot expire before anyone sees it.
#[component]
pub(crate) fn ToastHost() -> Element {
    let queue = TOASTS();
    // A capture page shows no toast (and starts no timer for one).
    let toast = if crate::capture_mode() {
        None
    } else {
        visible(&queue)
    };
    // One timer for the toast that is actually visible. A new id schedules the
    // next dismissal; dismissing runs the effect again for the next in line.
    let mut scheduled = use_signal(|| 0u64);
    use_effect(move || {
        let queue = TOASTS();
        let Some(toast) = visible(&queue).filter(|_| !crate::capture_mode()) else {
            scheduled.set(0);
            return;
        };
        if scheduled() == toast.id {
            return;
        }
        scheduled.set(toast.id);
        if let Some(after_ms) = auto_dismiss_for(toast) {
            schedule_dismiss(toast.id, after_ms);
        }
    });
    rsx! {
        div {
            id: "toast-region",
            class: "toast-region",
            role: "region",
            "aria-label": "Notifications",
            onmouseenter: move |_| {
                HOLD.write().0 = true;
                if let Some(toast) = visible(&TOASTS()) { pause(toast.id) }
            },
            onmouseleave: move |_| {
                HOLD.write().0 = false;
                if let Some(toast) = visible(&TOASTS()) { resume(toast.id) }
            },
            onkeydown: move |e| {
                if e.key() == Key::Escape && !e.data().is_composing() {
                    dismiss_visible();
                }
            },
            onfocusin: move |_| {
                HOLD.write().1 = true;
                if let Some(toast) = visible(&TOASTS()) { pause(toast.id) }
            },
            onfocusout: move |_| {
                HOLD.write().1 = false;
                if let Some(toast) = visible(&TOASTS()) { resume(toast.id) }
            },
            if let Some(toast) = toast {
                {
                    let id = toast.id;
                    let kind = toast.kind;
                    let role = kind.role();
                    let class = kind.class();
                    let message = toast.message.clone();
                    let action_label = toast.action_label;
                    let on_action = toast.on_action;
                    let waiting = queued(&queue);
                    rsx! {
                        div {
                            class: "toast {class}",
                            role: "{role}",
                            "aria-atomic": "true",
                            div { class: "toast-icon", {kind_icon(kind)} }
                            span { class: "toast-message", "{message}" }
                            if let (Some(label), Some(on_action)) = (action_label, on_action) {
                                button { class: "toast-action", r#type: "button", onclick: move |_| {
                                    on_action.call(());
                                    dismiss(id);
                                }, "{label}" }
                            }
                            if waiting > 0 {
                                span { class: "toast-waiting", "{waiting} more" }
                            }
                            button {
                                class: "toast-close",
                                r#type: "button",
                                "aria-label": "Dismiss notification",
                                onclick: move |_| dismiss(id),
                                Close {}
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(id: u64, kind: ToastKind) -> Toast {
        Toast {
            id,
            kind,
            message: format!("toast {id}"),
            action_label: None,
            on_action: None,
        }
    }

    #[test]
    fn errors_interrupt_and_persist_while_successes_are_polite() {
        assert_eq!(ToastKind::Error.role(), "alert");
        assert_eq!(ToastKind::Success.role(), "status");
        assert_eq!(ToastKind::Info.role(), "status");
        assert!(ToastKind::Error.persists());
        assert!(!ToastKind::Success.persists());
        assert_eq!(ToastKind::Warning.class(), "warning");
    }

    #[test]
    fn a_toast_with_an_action_closes_after_a_longer_wait() {
        fn app() -> Element {
            let plain = sample(1, ToastKind::Success);
            assert_eq!(auto_dismiss_for(&plain), Some(5_000));
            let undo = Toast {
                action_label: Some("Undo"),
                on_action: Some(EventHandler::new(|_: ()| {})),
                ..sample(2, ToastKind::Info)
            };
            assert_eq!(auto_dismiss_for(&undo), Some(8_000), "an Undo waits longer");
            let error = sample(3, ToastKind::Error);
            assert_eq!(auto_dismiss_for(&error), None);
            rsx! { span { "toast rule" } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }

    #[test]
    fn a_newer_toast_replaces_the_visible_one_and_dismiss_removes_by_id() {
        fn app() -> Element {
            clear();
            let first = push(ToastKind::Info, "Using Wi-Fi access.");
            let second = push(ToastKind::Info, "Using Shop.");
            assert_eq!(visible(&TOASTS.peek()).map(|t| t.id), Some(second));
            dismiss(second);
            assert_eq!(visible(&TOASTS.peek()).map(|t| t.id), Some(first));
            dismiss(first);
            assert!(visible(&TOASTS.peek()).is_none());
            rsx! { span { "toast queue" } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }

    #[test]
    fn undo_offers_stack_newest_first_and_a_print_closes_them_all() {
        fn app() -> Element {
            clear();
            let offer = |text: &str| {
                push_with_action(
                    ToastKind::Success,
                    text,
                    Some("Undo"),
                    Some(EventHandler::new(|_: ()| {})),
                )
            };
            let first = offer("Removed Shop.");
            let note = push(ToastKind::Info, "Saved");
            let second = offer("Using Wi-Fi access.");
            let ids: Vec<u64> = TOASTS.peek().iter().map(|t| t.id).collect();
            assert_eq!(ids, vec![first, note, second], "no offer is lost");
            assert_eq!(visible(&TOASTS.peek()).map(|t| t.id), Some(second));
            dismiss_actions();
            let ids: Vec<u64> = TOASTS.peek().iter().map(|t| t.id).collect();
            assert_eq!(
                ids,
                vec![note],
                "printing closes the offers, not other notes"
            );
            rsx! { span { "offers" } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }

    #[test]
    fn a_timer_replaces_any_running_timer_and_ends_its_script() {
        let script = schedule_script(7, 8_000);
        let cleared = script
            .find("clearTimeout(old.handle)")
            .expect("clears the old timer");
        let started = script.find("setTimeout(").expect("starts a timer");
        assert!(cleared < started, "the old timer goes first");
        assert!(script.contains("old.done()"), "the old script ends");
        assert!(script.contains("done();"), "the timer ends its own script");
        assert!(
            !script.contains("new Promise(() =>"),
            "no script waits forever"
        );
        assert!(script.contains("8000"));
        let pause = pause_script(7);
        assert!(pause.contains("clearTimeout(timer.handle)") && pause.contains("timer.done()"));
    }

    #[test]
    fn a_timer_resumes_only_when_neither_pointer_nor_focus_is_on_the_toast() {
        assert!(!held((false, false)));
        assert!(held((true, false)), "pointer over: stay paused");
        assert!(held((false, true)), "focus inside: stay paused");
        assert!(held((true, true)));
    }

    #[test]
    fn escape_closes_the_visible_toast_only() {
        fn app() -> Element {
            clear();
            let older = push(ToastKind::Info, "Saved");
            let newer = push(ToastKind::Info, "Using Shop.");
            dismiss_visible();
            let ids: Vec<u64> = TOASTS.peek().iter().map(|t| t.id).collect();
            assert_eq!(ids, vec![older], "{newer} closed, the older one is next");
            dismiss_visible();
            assert!(TOASTS.peek().is_empty());
            dismiss_visible();
            rsx! { span { "escape" } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }

    #[test]
    fn the_newest_toast_is_visible_and_the_rest_queue() {
        let queue = vec![sample(1, ToastKind::Success), sample(2, ToastKind::Info)];
        assert_eq!(visible(&queue).map(|t| t.id), Some(2));
        assert_eq!(queued(&queue), 1);
        assert!(visible(&[]).is_none());
        assert_eq!(queued(&[]), 0);
    }

    #[test]
    fn only_visible_non_errors_get_a_timer() {
        assert_eq!(auto_dismiss_after_ms(ToastKind::Success), Some(5_000));
        assert_eq!(auto_dismiss_after_ms(ToastKind::Info), Some(5_000));
        assert_eq!(auto_dismiss_after_ms(ToastKind::Warning), Some(5_000));
        assert_eq!(auto_dismiss_after_ms(ToastKind::Error), None);
    }

    #[test]
    fn the_region_mounts_with_a_toast_and_a_queued_one() {
        fn app() -> Element {
            clear();
            push(ToastKind::Success, "Saved");
            push(ToastKind::Error, "Could not save");
            rsx! { ToastHost {} }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }

    #[test]
    fn the_persistent_region_mounts_even_when_empty() {
        fn app() -> Element {
            clear();
            rsx! { ToastHost {} }
        }
        let mut dom = VirtualDom::new(app);
        assert!(
            !dom.rebuild_to_vec().edits.is_empty(),
            "the stable toast region is always in the DOM"
        );
    }
}
