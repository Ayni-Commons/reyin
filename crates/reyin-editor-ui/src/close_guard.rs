//! The desktop close guard: closing the window or choosing Quit with unsaved
//! changes asks Save first, Don't save or Cancel instead of quitting at once.
//!
//! The framework closes a window as soon as the close request has been seen and
//! offers no way to refuse it. What it does offer is a per-window close
//! behaviour: with `WindowHides` the window is hidden instead of dropped. So when
//! the label has unsaved changes the behaviour is switched to hiding before the
//! framework acts, and on the next turn of the app the window is shown again and
//! the behaviour put back. The question itself is drawn in the file strip, next to
//! the New label question (`file_bar`).

use crate::file_bar::{
    self, FILE_NOTE, NEW_PENDING, SAVE_FAILED, SaveError, fingerprint, is_unsaved,
};
use dioxus::desktop::{WindowCloseBehaviour, window};
use dioxus::prelude::*;
use reyin_editor_core::Editor;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// The question is showing.
pub(crate) static CLOSE_PENDING: GlobalSignal<bool> = Signal::global(|| false);

/// Counts close requests that must be answered with the question (the effect
/// that shows the window again follows it).
static ASKED: GlobalSignal<u64> = Signal::global(|| 0);

/// The id of the menu item that asks to quit (the system's own Quit would end the
/// process without asking).
pub(crate) const QUIT_ID: &str = "reyin:quit";

/// The label as the app started: closing without touching it needs no question.
static BASELINE: AtomicU64 = AtomicU64::new(0);

/// What a close request leads to.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Step {
    /// Let the window close.
    Close,
    /// Keep the window and ask.
    Ask,
}

/// A close request is answered with the question only when the label has unsaved
/// changes beyond the fresh label the app started with.
pub(crate) fn step(unsaved: bool, fingerprint: u64, baseline: u64) -> Step {
    if unsaved && fingerprint != baseline {
        Step::Ask
    } else {
        Step::Close
    }
}

/// The three answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Answer {
    Save,
    DontSave,
    Cancel,
}

/// What happens after an answer.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Next {
    /// Close the window now.
    Quit,
    /// Go back to the label.
    Back,
    /// Keep asking; the text says what went wrong.
    Keep(String),
}

/// Decide what an answer does. `save` writes the label (the same Save as the New
/// label question); the window never closes after a save that did not happen.
pub(crate) fn answer(
    given: Answer,
    save: impl FnOnce() -> Result<Option<String>, SaveError>,
) -> Next {
    match given {
        Answer::Cancel => Next::Back,
        Answer::DontSave => Next::Quit,
        Answer::Save => match save() {
            Ok(Some(_path)) => Next::Quit,
            // No file was written (only the browser build offers a download).
            Ok(None) => Next::Keep("The label was not saved. Save it before closing.".to_string()),
            Err(SaveError::Refused(sentence)) => Next::Keep(sentence),
            Err(SaveError::Write(why)) => Next::Keep(format!("{SAVE_FAILED} ({why})")),
        },
    }
}

/// Set while the framework has been told to hide the window for the question; the next event of
/// the window system brings it back, so a stalled page cannot leave the window hidden.
static HIDDEN: AtomicBool = AtomicBool::new(false);

/// What the window must do for one window-system event.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Move {
    /// Nothing.
    Nothing,
    /// Hide instead of closing (the framework acts right after this event).
    HideInstead,
    /// Show the window again and put its normal close behaviour back.
    Restore,
}

/// The move for an event. `ask` is only called for a close request and says whether the question
/// is needed. Any later event restores a window that was hidden for the question.
pub(crate) fn plan(hidden: &AtomicBool, close_requested: bool, ask: impl FnOnce() -> bool) -> Move {
    if close_requested {
        if ask() {
            hidden.store(true, Ordering::Relaxed);
            Move::HideInstead
        } else {
            Move::Nothing
        }
    } else if hidden.swap(false, Ordering::Relaxed) {
        Move::Restore
    } else {
        Move::Nothing
    }
}

/// Install the guard: remember the starting label, and watch for the window's
/// close request and for the Quit menu item.
pub(crate) fn use_close_guard(editor: Signal<Editor>) {
    use_hook(|| BASELINE.store(fingerprint(&editor.peek()), Ordering::Relaxed));
    dioxus::desktop::use_wry_event_handler(move |event, _| {
        use dioxus::desktop::tao::event::{Event, WindowEvent};
        let close_requested = matches!(
            event,
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            }
        );
        // This handler runs before the framework acts on the same event, and it runs for every
        // event of the window system, whether or not the page is answering.
        match plan(&HIDDEN, close_requested, || ask_or_close(editor, false)) {
            Move::Nothing => {}
            Move::HideInstead => window().set_close_behavior(WindowCloseBehaviour::WindowHides),
            Move::Restore => {
                let desktop = window();
                desktop.set_visible(true);
                desktop.set_focus();
                desktop.set_close_behavior(WindowCloseBehaviour::WindowCloses);
            }
        }
    });
    // The question gets the keyboard once the page has drawn it.
    use_effect(move || {
        if ASKED() > 0 {
            crate::library_panel::focus_after_render("close-confirm-save");
        }
    });
}

/// File > Quit: the same question as closing the window.
pub(crate) fn request_quit(editor: Signal<Editor>) {
    ask_or_close(editor, true);
}

/// Ask when the label needs it (true). Otherwise (false) close the window now if
/// `close_now`; a window close request closes it by itself.
fn ask_or_close(editor: Signal<Editor>, close_now: bool) -> bool {
    crate::canvas::flush_text_edit();
    let ed = editor.peek();
    match step(
        is_unsaved(&ed),
        fingerprint(&ed),
        BASELINE.load(Ordering::Relaxed),
    ) {
        Step::Close => {
            if close_now {
                window().close();
            }
            false
        }
        Step::Ask => {
            // One question at a time.
            *NEW_PENDING.write() = false;
            file_bar::cancel_pending_open();
            *CLOSE_PENDING.write() = true;
            *ASKED.write() += 1;
            true
        }
    }
}

/// Carry out an answer from the question.
pub(crate) fn respond(editor: Signal<Editor>, given: Answer) {
    spawn(async move {
        if given == Answer::Save {
            // A half-typed edit is applied before the file is written.
            crate::flush_active_field().await;
        }
        match answer(given, || file_bar::save_current(&editor.peek())) {
            Next::Quit => {
                *CLOSE_PENDING.write() = false;
                window().close();
            }
            Next::Back => {
                *CLOSE_PENDING.write() = false;
                crate::print::status::focus_mode_button();
            }
            Next::Keep(note) => *FILE_NOTE.write() = (note, true),
        }
    });
}

/// The question, drawn in the file strip.
#[component]
pub(crate) fn CloseQuestion(editor: Signal<Editor>) -> Element {
    if !CLOSE_PENDING() {
        return VNode::empty();
    }
    // What Save first would leave out, said before the button.
    let left_out = file_bar::not_kept_sentence(&editor.read());
    rsx! {
        span {
            class: "confirm",
            role: "group",
            "aria-live": "polite",
            onkeydown: move |e: KeyboardEvent| {
                if e.key() == Key::Escape {
                    e.prevent_default();
                    e.stop_propagation();
                    respond(editor, Answer::Cancel);
                }
            },
            "Close reyin? The current label has unsaved changes.{left_out}"
            button {
                id: "close-confirm-save",
                class: "primary",
                r#type: "button",
                onclick: move |_| respond(editor, Answer::Save),
                "Save first"
            }
            button {
                class: "danger",
                r#type: "button",
                onclick: move |_| respond(editor, Answer::DontSave),
                "Don't save"
            }
            button {
                class: "text-button",
                r#type: "button",
                onclick: move |_| respond(editor, Answer::Cancel),
                "Cancel"
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_label_closes_at_once() {
        assert_eq!(step(false, 7, 1), Step::Close);
    }

    #[test]
    fn the_fresh_label_the_app_started_with_closes_at_once() {
        assert_eq!(step(true, 5, 5), Step::Close);
    }

    #[test]
    fn unsaved_changes_ask_first() {
        assert_eq!(step(true, 7, 1), Step::Ask);
    }

    #[test]
    fn a_hidden_window_comes_back_on_the_next_event_without_the_page() {
        let hidden = AtomicBool::new(false);
        // A close request with nothing to ask leaves the window to the framework.
        assert_eq!(plan(&hidden, true, || false), Move::Nothing);
        assert_eq!(
            plan(&hidden, false, || panic!("not a close request")),
            Move::Nothing
        );
        // Unsaved: hide for the question, then the very next event restores, once.
        assert_eq!(plan(&hidden, true, || true), Move::HideInstead);
        assert_eq!(
            plan(&hidden, false, || panic!("not a close request")),
            Move::Restore
        );
        assert_eq!(
            plan(&hidden, false, || panic!("not a close request")),
            Move::Nothing
        );
    }

    #[test]
    fn the_close_question_names_a_value_the_file_does_not_keep() {
        fn app() -> Element {
            let editor = use_signal(crate::file_bar::test_editor_with_logo);
            use_hook(|| *CLOSE_PENDING.write() = true);
            rsx! { CloseQuestion { editor } }
        }
        let mut dom = VirtualDom::new(app);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        let question = "Close reyin? The current label has unsaved changes. Logo will not be saved in the file.";
        let at = html.find(question).unwrap_or_else(|| panic!("{html}"));
        assert!(at < html.find("Save first").expect("button"), "{html}");
    }

    #[test]
    fn cancel_goes_back_and_never_saves() {
        let next = answer(Answer::Cancel, || panic!("Cancel must not save"));
        assert_eq!(next, Next::Back);
    }

    #[test]
    fn dont_save_quits_without_writing() {
        let next = answer(Answer::DontSave, || panic!("Don't save must not save"));
        assert_eq!(next, Next::Quit);
    }

    #[test]
    fn a_saved_file_quits() {
        let next = answer(Answer::Save, || Ok(Some("/docs/a.json".to_string())));
        assert_eq!(next, Next::Quit);
    }

    #[test]
    fn a_failed_save_keeps_the_window_and_says_why() {
        let next = answer(Answer::Save, || {
            Err(SaveError::Write("disk full".to_string()))
        });
        match next {
            Next::Keep(note) => assert!(note.contains("disk full"), "{note}"),
            other => panic!("expected to keep asking, got {other:?}"),
        }
    }

    #[test]
    fn a_label_too_large_to_save_keeps_the_window_with_its_own_sentence() {
        let sentence = "This label is too large to save. Remove an image or some values.";
        let next = answer(Answer::Save, || {
            Err(SaveError::Refused(sentence.to_string()))
        });
        assert_eq!(next, Next::Keep(sentence.to_string()));
    }

    #[test]
    fn a_save_that_wrote_nothing_keeps_the_window() {
        let next = answer(Answer::Save, || Ok(None));
        assert!(matches!(next, Next::Keep(_)));
    }
}
