//! Toast and live-region host. One toast is
//! visible at a time and the rest queue; success toasts dismiss after five
//! seconds (hover/focus pauses the timer), error toasts and toasts with an
//! action (Undo and the like) persist until they are closed or used. Toasts
//! never take focus: success is role=status and error is role=alert.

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

/// [`auto_dismiss_after_ms`] for a whole toast: a toast with an action never
/// closes on its own, so an Undo stays available until the person dismisses it
/// (a five-second timer would make the offer useless).
pub(crate) fn auto_dismiss_for(toast: &Toast) -> Option<u32> {
    if toast.on_action.is_some() {
        None
    } else {
        auto_dismiss_after_ms(toast.kind)
    }
}

fn schedule_dismiss(id: u64, after_ms: u32) {
    let script = format!(
        "const handle = setTimeout(() => dioxus.send({id}), {after_ms});
window.__reyinToasts = window.__reyinToasts || {{}};
window.__reyinToasts[{id}] = handle;
await new Promise(() => {{}});"
    );
    spawn(async move {
        let mut eval = document::eval(&script);
        if let Ok(id) = eval.recv::<u64>().await {
            dismiss(id);
        }
    });
}

/// Stop a success toast's timer while the pointer or focus is on it.
pub(crate) fn pause(id: u64) {
    let _ = document::eval(&format!(
        "if (window.__reyinToasts && window.__reyinToasts[{id}]) {{ clearTimeout(window.__reyinToasts[{id}]); delete window.__reyinToasts[{id}]; }}"
    ));
}

/// Restart the dismissal timer after hover/focus leaves, so a paused toast is
/// still read and then closes. Only the visible toast has a timer.
pub(crate) fn resume(id: u64) {
    let toast = TOASTS.peek().iter().find(|toast| toast.id == id).cloned();
    if let Some(after_ms) = toast.as_ref().and_then(auto_dismiss_for) {
        schedule_dismiss(id, after_ms);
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
            onmouseenter: move |_| if let Some(toast) = visible(&TOASTS()) { pause(toast.id) },
            onmouseleave: move |_| if let Some(toast) = visible(&TOASTS()) { resume(toast.id) },
            onfocusin: move |_| if let Some(toast) = visible(&TOASTS()) { pause(toast.id) },
            onfocusout: move |_| if let Some(toast) = visible(&TOASTS()) { resume(toast.id) },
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
    fn a_toast_with_an_action_does_not_close_on_its_own() {
        fn app() -> Element {
            let plain = sample(1, ToastKind::Success);
            assert_eq!(auto_dismiss_for(&plain), Some(5_000));
            let undo = Toast {
                action_label: Some("Undo"),
                on_action: Some(EventHandler::new(|_: ()| {})),
                ..sample(2, ToastKind::Info)
            };
            assert_eq!(auto_dismiss_for(&undo), None, "an Undo stays available");
            let error = sample(3, ToastKind::Error);
            assert_eq!(auto_dismiss_for(&error), None);
            rsx! { span { "toast rule" } }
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
