//! The "Saved ..." note of the file strip goes away by itself. Other notes stay until dismissed:
//! an error, a sentence that tells the person what to do next ("choose Replace to continue"), and a
//! Save note that names values the file does not keep.

use crate::file_bar::{FILE_NOTE, NOT_KEPT_END};
use dioxus::prelude::*;

/// How long the note stays before it goes, and how long it waits again while the pointer or the
/// keyboard focus is on the strip. Long enough for a screen reader that is still speaking.
const STAYS_MS: u32 = 10_000;
const RECHECK_MS: u32 = 2_000;

/// Whether this note is one that goes away by itself: a plain "Saved ..." that is not an
/// error and leaves no value out.
fn goes_by_itself(note: &(String, bool)) -> bool {
    !note.1 && note.0.starts_with("Saved") && !note.0.ends_with(NOT_KEPT_END)
}

/// Runs in the page: waits, then again for as long as the pointer is over the note or its
/// Dismiss button, or the button has the focus, and sends one message when it is time. A fixed
/// text; nothing from the note reaches it.
fn wait_script() -> String {
    format!(
        "await new Promise((done) => setTimeout(done, {STAYS_MS}));
for (;;) {{
  const note = document.querySelector('span.note[role=\"status\"]');
  const dismiss = note && note.nextElementSibling;
  const held = (note && note.matches(':hover')) || (dismiss && dismiss.matches(':hover, :focus'));
  if (!held) break;
  await new Promise((done) => setTimeout(done, {RECHECK_MS}));
}}
dioxus.send(1);"
    )
}

/// Waits in the page until the note should go. False when the page cannot say (no page). In a
/// test there is no page and no ten seconds: the time is up at once, so a test can see what the
/// effect does with the note.
#[cfg(not(test))]
async fn time_is_up() -> bool {
    let mut wait = document::eval(&wait_script());
    wait.recv::<u32>().await.is_ok()
}

#[cfg(test)]
async fn time_is_up() -> bool {
    true
}

/// Clears a "Saved ..." note some seconds after it appears. A newer note is never cleared by an
/// older timer: each note counts, and a timer clears only the one it was started for.
pub(crate) fn use_expire_saved_note() {
    let mut count = use_signal(|| 0u32);
    use_effect(move || {
        let note = FILE_NOTE();
        if !goes_by_itself(&note) || crate::capture_mode() {
            return;
        }
        let mine = *count.peek() + 1;
        count.set(mine);
        spawn(async move {
            if time_is_up().await && *count.peek() == mine {
                let now = FILE_NOTE.peek().clone();
                if now == note {
                    *FILE_NOTE.write() = (String::new(), false);
                }
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only a plain "Saved ..." note leaves on its own: the errors and the instructions stay.
    #[test]
    fn only_a_plain_saved_note_goes_by_itself() {
        let note = |text: &str, bad: bool| (text.to_string(), bad);
        assert!(goes_by_itself(&note("Saved my-label.reyin.json.", false)));
        assert!(goes_by_itself(&note("Saved where you chose.", false)));
        assert!(goes_by_itself(&note("Saved to /tmp/a.reyin.json.", false)));
        assert!(!goes_by_itself(&note("Saved? No: the disk is full.", true)));
        for left_out in ["Logo is", "Logo and Photo are"] {
            let text = format!("Saved a.reyin.json. {left_out} not saved in the file.");
            assert!(!goes_by_itself(&note(&text, false)), "{text}");
        }
        assert!(!goes_by_itself(&note("Opened my-label.reyin.json.", false)));
        assert!(!goes_by_itself(&note(
            "After the label file is saved, choose Replace to continue.",
            false
        )));
        assert!(!goes_by_itself(&note("", false)));
    }

    /// Runs the page until its tasks have nothing left to do.
    async fn settle(dom: &mut VirtualDom) {
        for _ in 0..4 {
            let _ = tokio::time::timeout(std::time::Duration::from_millis(20), dom.wait_for_work())
                .await;
            dom.render_immediate_to_vec();
        }
    }

    /// The hook itself: a "Saved ..." note is cleared once its time is up (every time one is
    /// shown), and a note that asks the person to do something stays.
    #[tokio::test]
    async fn the_hook_clears_a_saved_note_and_leaves_every_other_note() {
        fn page() -> Element {
            use_expire_saved_note();
            rsx! {}
        }
        let mut dom = VirtualDom::new(page);
        dom.rebuild_in_place();
        let note = |dom: &VirtualDom| dom.in_runtime(|| FILE_NOTE.peek().clone());
        let set = |dom: &VirtualDom, text: &str, bad: bool| {
            dom.in_runtime(|| *FILE_NOTE.write() = (text.to_string(), bad));
        };
        set(&dom, "Saved a.reyin.json.", false);
        settle(&mut dom).await;
        assert_eq!(note(&dom), (String::new(), false), "the saved note went");
        set(&dom, "Saved b.reyin.json.", false);
        settle(&mut dom).await;
        assert_eq!(note(&dom).0, "", "and the next one goes too");
        set(
            &dom,
            "After the label file is saved, choose Replace to continue.",
            false,
        );
        settle(&mut dom).await;
        assert!(note(&dom).0.starts_with("After"), "an instruction stays");
        set(&dom, "Saved? No: the disk is full.", true);
        settle(&mut dom).await;
        assert!(note(&dom).1, "an error stays");
    }

    /// The app mounts the hook; without it the note would stay for ever.
    #[test]
    fn the_app_mounts_the_hook() {
        let source = include_str!("lib.rs");
        let app = &source[source.find("pub fn App() -> Element").expect("the app")..];
        let app = &app[..app.find("\n}\n").expect("its end")];
        assert!(app.contains("note_expiry::use_expire_saved_note();"));
    }

    /// The wait is a fixed script: it holds while the strip is pointed at or focused.
    #[test]
    fn the_wait_holds_while_the_note_is_pointed_at_or_focused() {
        let script = wait_script();
        assert!(script.contains("10000") && script.contains("2000"));
        assert!(script.contains(":hover") && script.contains(":focus"));
        assert!(script.contains("dioxus.send(1)"));
    }
}
