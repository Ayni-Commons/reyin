//! "Calibrate for this roll" in Printer settings (desktop only): the printer measures the loaded
//! roll with its own sensor command (TSPL `GAPDETECT` for gap stock, `BLINEDETECT` for black-mark
//! stock, ZPL `~JC`).
//!
//! Whether it is offered and what it sends come from one rule,
//! `reyin_model::driver::calibration_commands` (the profile's sensor and the driver's command).
//! The command goes through the core printer (`Printer::calibrate_for`), the same path as a
//! print, never through a raw-bytes entry point. The browser build prints through its own
//! encoder and has no core printer, so this module is not compiled there.
//!
//! The busy checks see only this app's own jobs: the Print screen's sends, the host's core
//! queue (checked before sending) and, in the core, jobs on the short-lived manager the
//! calibration opens. Another app printing on the same printer is not seen; the printer's own
//! state is the last guard.

use dioxus::prelude::*;
use reyin_model::media::MediaKind;
use reyin_model::options::MediaTracking;

use crate::print_tab::focus_id;
use crate::real_print::CalibrateError;

/// Asked before anything is sent.
pub(crate) const CONFIRM: &str = "Calibrating feeds a few labels. Load the roll you will print on.";
/// Shown when the printer finished calibrating.
pub(crate) const SENT: &str = "Calibration sent. Print a test label.";
/// Shown while the printer calibrates.
const SENDING: &str = "Calibrating… the printer feeds a few labels.";

/// Where the action is. The Print screen owns it (one signal), so a print and a calibration
/// never start together.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum Step {
    /// Only the button.
    #[default]
    Idle,
    /// The confirmation is open.
    Asking,
    /// The command is on its way; the printer feeds labels.
    Sending,
    /// How it ended, in words for the user, for the printer choice it was sent to.
    Done {
        ok: bool,
        text: String,
        target: String,
    },
}

impl Step {
    /// Whether the printer is busy with a calibration.
    pub(crate) fn is_sending(&self) -> bool {
        matches!(self, Step::Sending)
    }
}

/// What the label's stock asks the printer to track, or `None` when there is nothing to
/// calibrate (continuous stock and receipts).
fn tracking_of(kind: MediaKind) -> Option<MediaTracking> {
    match kind {
        MediaKind::BlackMark => Some(MediaTracking::Mark),
        MediaKind::DieCut | MediaKind::Tag => Some(MediaTracking::Gap),
        MediaKind::Continuous | MediaKind::Receipt => None,
    }
}

/// What the action calibrates for the chosen printer and a label of `kind`, or `None` when it is
/// hidden: nothing to calibrate, an unknown profile, no sensor for the stock, or a driver with no
/// calibration command. The stop advice and the Label properties tip name the button exactly
/// when this is `Some` for the label's own stock.
pub(crate) fn tracking_for(choice: &str, kind: MediaKind) -> Option<MediaTracking> {
    let tracking = tracking_of(kind)?;
    let profile_id = crate::print::discovery::profile_id_of(choice)?;
    let profile = reyin_profiles::Catalog::builtin().device(&profile_id)?;
    let driver = reyin::Drivers::all()
        .into_iter()
        .find(|driver| driver.id() == profile.driver)?;
    reyin_model::driver::calibration_commands(&*driver, profile, tracking).map(|_| tracking)
}

/// Calibrate the chosen printer, as a print is sent: after printer searches end. `sending` is
/// the caller's one-sender guard, held until the printer is idle again.
pub(crate) async fn calibrate(
    target: String,
    tracking: MediaTracking,
    sending: crate::print::wire::SendInFlight,
) -> Step {
    if !crate::print::wire::wait_for_searches().await {
        let why = crate::print::wire::SEARCH_DID_NOT_END.to_string();
        return finished(target, Err(CalibrateError::NotSent(why)));
    }
    let choice = target.clone();
    let result = tokio::task::spawn_blocking(move || {
        let _sending = sending;
        crate::real_print::calibrate(&choice, tracking)
    })
    .await
    .map_err(|e| CalibrateError::Unconfirmed(format!("calibration task failed: {e}")))
    .and_then(|result| result);
    finished(target, result)
}

/// The result line for a finished calibration sent to `target`.
pub(crate) fn finished(target: String, result: Result<(), CalibrateError>) -> Step {
    let (ok, text) = match result {
        Ok(()) => (true, SENT.to_string()),
        Err(CalibrateError::NotSent(why)) => (
            false,
            format!("Not calibrated: {why}. Check the printer and the roll, then try again."),
        ),
        Err(CalibrateError::Unconfirmed(why)) => (
            false,
            format!("Could not confirm calibration: {why}. The printer may still have calibrated."),
        ),
    };
    Step::Done { ok, text, target }
}

/// The element id of the action's button.
const BUTTON_ID: &str = "print-calibrate";
/// The element id of the confirmation's "Calibrate" button.
const CONFIRM_ID: &str = "print-calibrate-confirm";

/// The action in Printer settings for the printer `choice`: a button, then a confirmation, then
/// the result (a result for another printer is not shown). `blocked` while a label prints, the
/// queue sends or a search runs; `on_confirm` starts the calibration.
#[component]
pub(crate) fn CalibrateRoll(
    step: Signal<Step>,
    choice: String,
    blocked: bool,
    on_confirm: EventHandler<()>,
) -> Element {
    let current = step();
    let sending = current.is_sending();
    let (ok, text) = match &current {
        Step::Done { ok, text, target } if *target == choice => (*ok, text.clone()),
        Step::Sending => (true, SENDING.to_string()),
        _ => (true, String::new()),
    };
    let mut cancel = move || {
        step.set(Step::Idle);
        focus_id(BUTTON_ID);
    };
    rsx! {
        div { class: "print-calibrate",
            if current == Step::Asking {
                div {
                    onkeydown: move |e| {
                        if e.key() == Key::Escape {
                            // Close the question only, not the whole settings panel.
                            e.stop_propagation();
                            cancel();
                        }
                    },
                    p { id: "print-calibrate-ask", class: "notice", "{CONFIRM}" }
                    div { class: "actions",
                        button {
                            id: CONFIRM_ID,
                            r#type: "button",
                            disabled: blocked,
                            "aria-describedby": "print-calibrate-ask",
                            onclick: move |_| {
                                on_confirm.call(());
                                focus_id(BUTTON_ID);
                            },
                            "Calibrate"
                        }
                        button {
                            class: "ghost",
                            r#type: "button",
                            onclick: move |_| cancel(),
                            "Cancel"
                        }
                    }
                }
            } else {
                // While it runs the button stays focusable (aria-disabled), so the keyboard
                // focus does not fall back to the page.
                button {
                    id: BUTTON_ID,
                    r#type: "button",
                    disabled: blocked && !sending,
                    "aria-disabled": if sending { Some("true") } else { None },
                    title: if blocked && !sending { Some("Wait for the printer to finish") } else { None },
                    onclick: move |_| {
                        if !step.peek().is_sending() {
                            step.set(Step::Asking);
                            focus_id(CONFIRM_ID);
                        }
                    },
                    "Calibrate for this roll"
                }
            }
            // Always mounted, so progress and the result are announced when they change.
            p { class: "hint", role: "status",
                if ok { "{text}" }
            }
            if !ok {
                p { class: "notice warn", role: "alert", "{text}" }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Render the action at `start` for the printer `choice`, as the Print screen shows it.
    fn html(start: Step, choice: &str, blocked: bool) -> String {
        #[derive(Clone)]
        struct Start(Step, String, bool);
        fn app() -> Element {
            let start = use_context::<Start>();
            let step = use_signal(|| start.0.clone());
            rsx! { CalibrateRoll { step, choice: start.1, blocked: start.2, on_confirm: |_| {} } }
        }
        let start = Start(start, choice.to_string(), blocked);
        let mut dom = VirtualDom::new(app).with_root_context(start);
        dom.rebuild_in_place();
        dioxus_ssr::render(&dom)
    }

    #[test]
    fn the_button_asks_before_it_sends() {
        let idle = html(Step::Idle, "p", false);
        assert!(idle.contains("Calibrate for this roll"), "{idle}");
        assert!(!idle.contains(CONFIRM), "{idle}");
        let asking = html(Step::Asking, "p", false);
        assert!(asking.contains(CONFIRM), "{asking}");
        assert!(
            asking.contains("aria-describedby=\"print-calibrate-ask\""),
            "{asking}"
        );
        assert!(asking.contains(">Cancel<"), "{asking}");
    }

    #[test]
    fn the_button_waits_for_a_print_and_for_itself() {
        let blocked = html(Step::Idle, "p", true);
        assert!(blocked.contains(" disabled"), "{blocked}");
        let free = html(Step::Idle, "p", false);
        assert!(!free.contains("disabled"), "{free}");
        // Running: still focusable, marked unavailable, and the progress is in the status line.
        let sending = html(Step::Sending, "p", true);
        assert!(sending.contains("aria-disabled=\"true\""), "{sending}");
        assert!(!sending.contains(" disabled"), "{sending}");
        let status = sending.split("role=\"status\"").nth(1).expect("status");
        assert!(status.contains(SENDING), "{sending}");
    }

    #[test]
    fn the_result_is_announced_in_plain_words() {
        let ok = html(finished("p".into(), Ok(())), "p", false);
        assert!(ok.contains("role=\"status\"") && ok.contains(SENT), "{ok}");
        let refused = finished("p".into(), Err(CalibrateError::NotSent("busy".into())));
        let refused = html(refused, "p", false);
        assert!(refused.contains("role=\"alert\""), "{refused}");
        assert!(refused.contains("Not calibrated: busy."), "{refused}");
        let late = finished(
            "p".into(),
            Err(CalibrateError::Unconfirmed("timeout".into())),
        );
        let late = html(late, "p", false);
        assert!(
            late.contains(
                "Could not confirm calibration: timeout. The printer may still have calibrated."
            ),
            "{late}"
        );
    }

    #[test]
    fn a_result_stays_with_its_printer() {
        let other = html(finished("p".into(), Ok(())), "another", false);
        assert!(!other.contains(SENT), "{other}");
    }

    #[test]
    fn continuous_stock_has_nothing_to_calibrate() {
        assert_eq!(tracking_of(MediaKind::Continuous), None);
        assert_eq!(tracking_of(MediaKind::BlackMark), Some(MediaTracking::Mark));
        assert_eq!(tracking_of(MediaKind::DieCut), Some(MediaTracking::Gap));
    }
}
