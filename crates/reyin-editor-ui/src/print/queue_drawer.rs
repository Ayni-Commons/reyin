//! The print queue drawer (mockup P-18, part 2; decision D2). Both builds draw **one** list of
//! the contract: on the desktop `crate::screens::queue::workspace::CoreQueueSection` (pictures,
//! labels, packs and batches from the core queue), on the web
//! `crate::print::web_queue::WebQueueSection` (picture items from the web owner), through the
//! same `QueueApi` and the same `QueueSection`.

use crate::ui::icons::Close;
use dioxus::prelude::*;

/// The Queue button of the toolbar: opens the drawer and shows how many items wait.
#[component]
pub(crate) fn QueueButton(scope: &'static str) -> Element {
    let count = queue_count();
    #[cfg(feature = "native-api")]
    use_hook(|| spawn(crate::screens::queue::workspace::count_loop()));
    // The web build's count lives in its queue host and follows every change there.
    #[cfg(not(feature = "native-api"))]
    use_hook(|| {
        crate::print::web_queue::host();
    });
    let label = queue_button_label(count);
    rsx! {
        button {
            id: "toolbar-queue-{scope}",
            class: "queue-trigger",
            r#type: "button",
            "aria-label": "{label}",
            "aria-haspopup": "dialog",
            title: "The print queue",
            onclick: move |_| crate::print::queue_drawer::open_drawer(),
            span { "Queue" }
            if count > 0 {
                span { class: "queue-count", "aria-hidden": "true", "{count}" }
            }
        }
    }
}

/// Whether the drawer is open (the same signal on both builds).
pub(crate) static QUEUE_OPEN: GlobalSignal<bool> = Signal::global(|| false);

/// Open the drawer.
pub(crate) fn open_drawer() {
    *QUEUE_OPEN.write() = true;
}

/// Close the drawer.
pub(crate) fn close_drawer() {
    *QUEUE_OPEN.write() = false;
}

/// The queue items the toolbar counts: the one list of this build.
fn queue_count() -> usize {
    #[cfg(feature = "native-api")]
    {
        *crate::screens::queue::workspace::CORE_COUNT.read() as usize
    }
    #[cfg(not(feature = "native-api"))]
    {
        *crate::print::web_queue::QUEUE_COUNT.read() as usize
    }
}

/// The accessible name of the Queue button.
pub(crate) fn queue_button_label(count: usize) -> String {
    match count {
        0 => "Print queue, empty".to_string(),
        1 => "Print queue, 1 job".to_string(),
        n => format!("Print queue, {n} jobs"),
    }
}

/// The drawer header's summary: the one list's count.
fn drawer_summary() -> String {
    #[cfg(feature = "native-api")]
    {
        queue_link_summary(*crate::screens::queue::workspace::CORE_COUNT.read() as usize)
    }
    #[cfg(not(feature = "native-api"))]
    {
        crate::print::web_queue::summary()
    }
}

/// The Print screen's "View queue (…)" text for the one list (the desktop's header and the
/// Print screen; the web header uses `web_queue::summary`).
#[cfg_attr(not(feature = "native-api"), allow(dead_code))]
pub(crate) fn queue_link_summary(count: usize) -> String {
    match count {
        0 => "empty".to_string(),
        1 => "1 item".to_string(),
        n => format!("{n} items"),
    }
}

/// The drawer. Mounted only while it is open, outside the zoomed shell.
#[component]
pub(crate) fn QueueDrawer() -> Element {
    if !QUEUE_OPEN() {
        return rsx! {};
    }
    rsx! { QueueSheet {} }
}

#[component]
fn QueueSheet() -> Element {
    // A native dialog opened with showModal(): the platform focus trap, the
    // inert page behind it and Escape. The opener gets the focus back.
    use_effect(move || {
        let _ = document::eval(
            "const d = document.getElementById('queue-sheet');
if (d && !d.open) { window.__reyinQueueFocus = document.activeElement; try { d.showModal(); } catch (e) { d.setAttribute('open', ''); } }
const h = document.getElementById('queue-title'); if (h) h.focus();",
        );
    });
    use_drop(move || {
        let _ = document::eval(
            "const d = document.getElementById('queue-sheet'); if (d && d.open) d.close();
const p = window.__reyinQueueFocus; if (p && document.contains(p)) p.focus();",
        );
    });
    let summary = drawer_summary();
    rsx! {
        dialog {
            id: "queue-sheet",
            "data-testid": "print-queue",
            class: "sheet sheet-queue",
            "aria-labelledby": "queue-title",
            oncancel: move |e| {
                e.prevent_default();
                close_drawer();
            },
            header { class: "sheet-head",
                h2 { id: "queue-title", tabindex: "-1", "Print queue" }
                span { class: "queue-summary", "{summary}" }
                button {
                    class: "icon-button",
                    r#type: "button",
                    "aria-label": "Close the print queue",
                    onclick: move |_| close_drawer(),
                    Close {}
                }
            }
            div { class: "sheet-body queue-body",
                if cfg!(feature = "desktop") { RetiredQueueNotice {} }
                {body()}
            }
        }
    }
}

/// Tell the person about the old file before discarding it. Failed removal remains retryable.
#[component]
fn RetiredQueueNotice() -> Element {
    #[cfg(feature = "desktop")]
    {
        let mut file = use_signal(crate::storage::retired_queue_file);
        let mut failed = use_signal(|| false);
        let Some(path) = file() else {
            return rsx! {};
        };
        rsx! {
            div { class: "cq-retired-notice",
                p { class: "hint", role: "status",
                    "Labels queued in an earlier version of Reyin were left in an old queue file. Add them again if you still need to print them."
                }
                button {
                    class: "ghost",
                    r#type: "button",
                    onclick: move |_| match crate::storage::discard_retired_queue(&path) {
                        Ok(()) => file.set(None),
                        Err(_) => failed.set(true),
                    },
                    "Discard old queue file"
                }
                if failed() {
                    p { class: "hint", role: "alert", "Reyin could not discard the old queue file. Try again." }
                }
            }
        }
    }
    #[cfg(not(feature = "desktop"))]
    rsx! {}
}

/// The drawer's body: the contract's one list, drawn by the build's controller.
fn body() -> Element {
    #[cfg(feature = "native-api")]
    {
        rsx! { crate::screens::queue::workspace::CoreQueueSection {} }
    }
    #[cfg(not(feature = "native-api"))]
    {
        rsx! { crate::print::web_queue::WebQueueSection {} }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_queue_button_names_its_count() {
        assert_eq!(queue_button_label(0), "Print queue, empty");
        assert_eq!(queue_button_label(1), "Print queue, 1 job");
        assert_eq!(queue_button_label(3), "Print queue, 3 jobs");
    }

    #[test]
    fn the_queue_link_names_its_count() {
        assert_eq!(queue_link_summary(0), "empty");
        assert_eq!(queue_link_summary(1), "1 item");
        assert_eq!(queue_link_summary(4), "4 items");
    }
}
