//! Truthful print status (F-04): sending, sent, a reported printer result, a
//! failure with a next step, and cannot-draw. A success claim needs a printer
//! result; "sent" is never shown as "printed", and the heading names the real
//! target (printer, Simulator or print server).

use crate::ui::icons::{Alert, Check, Info};
use dioxus::prelude::*;

/// Where the job went, so headings never call a Simulator or a print server a
/// printer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SendOrigin {
    /// A physical printer (or a browser-driven USB printer).
    Printer,
    /// The desktop Simulator; it checks the app and prints no paper.
    #[cfg_attr(not(feature = "desktop"), allow(dead_code))]
    Simulator,
    /// The optional web print server.
    #[cfg_attr(feature = "desktop", allow(dead_code))]
    Server,
}

impl SendOrigin {
    pub(crate) fn noun(self) -> &'static str {
        match self {
            Self::Printer => "printer",
            Self::Simulator => "simulator",
            Self::Server => "print server",
        }
    }

    fn reported_heading(self) -> &'static str {
        match self {
            Self::Printer => "The printer reported a result",
            Self::Simulator => "The simulator reported a result",
            Self::Server => "The print server reported a result",
        }
    }

    fn failure_next(self) -> &'static str {
        match self {
            Self::Printer => "Check the printer and the connection, then try again.",
            Self::Simulator => "Check the app log; the simulator does not print paper.",
            Self::Server => "Check the print server and the network, then try again.",
        }
    }

    fn sent_next(self) -> &'static str {
        match self {
            Self::Printer => {
                "This only means the job left the app; check the printer before printing again."
            }
            Self::Simulator => "The simulator checks the app only; no paper was printed.",
            Self::Server => {
                "This only means the print server accepted the job; check the printer output."
            }
        }
    }
}

/// The outcome of one send attempt, before display status.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SendOutcome {
    /// The job left the app; no printed-label result is known.
    Sent { detail: String },
    /// The target reported a result.
    Reported { detail: String },
    /// The job failed, with a concrete next step. (The desktop path maps a
    /// printer outcome here; the browser path raises failures as errors.)
    #[cfg_attr(not(feature = "desktop"), allow(dead_code))]
    Failed { reason: String, next: String },
}

/// The origin and outcome of one send attempt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SendResult {
    pub(crate) origin: SendOrigin,
    pub(crate) outcome: SendOutcome,
}

/// What the Print step shows after a send attempt (and while sending).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PrintStatus {
    /// Nothing has been sent yet.
    Idle,
    /// The job is in flight.
    Sending { test: bool, origin: SendOrigin },
    /// The job was sent; no printed-label result is known.
    Sent {
        test: bool,
        origin: SendOrigin,
        detail: String,
        at: String,
    },
    /// The target reported a result.
    Reported {
        test: bool,
        origin: SendOrigin,
        detail: String,
        at: String,
    },
    /// The job failed; next is what to try.
    Failed {
        test: bool,
        origin: SendOrigin,
        reason: String,
        next: String,
    },
    /// The label could not be rendered, so nothing was sent.
    CannotDraw { reason: String, test: bool },
}

impl PrintStatus {
    pub(crate) fn idle() -> Self {
        Self::Idle
    }

    /// Build the display status from one send result.
    pub(crate) fn from_send(result: SendResult, test: bool) -> Self {
        let SendResult { origin, outcome } = result;
        match outcome {
            SendOutcome::Sent { detail } => Self::Sent {
                test,
                origin,
                detail,
                at: clock_now(),
            },
            SendOutcome::Reported { detail } => Self::Reported {
                test,
                origin,
                detail,
                at: clock_now(),
            },
            SendOutcome::Failed { reason, next } => Self::Failed {
                test,
                origin,
                reason,
                next,
            },
        }
    }

    /// The result after several copies: the target's count covers the last copy only, so the
    /// line says so instead of sitting beside "5 of 5 copies sent" as if only one label printed.
    pub(crate) fn of_last_copy(self, copies: u32) -> Self {
        match self {
            Self::Reported {
                test,
                origin,
                detail,
                at,
            } if copies > 1 => Self::Reported {
                test,
                origin,
                detail: format!("For the last of {copies} copies: {detail}"),
                at,
            },
            other => other,
        }
    }

    /// A failure raised before sending (discovery, transport, server).
    pub(crate) fn failed(reason: impl Into<String>, test: bool, origin: SendOrigin) -> Self {
        Self::Failed {
            test,
            origin,
            reason: reason.into(),
            next: origin.failure_next().to_string(),
        }
    }

    /// Nothing was sent because the label did not render.
    pub(crate) fn cannot_draw(reason: impl Into<String>, test: bool) -> Self {
        Self::CannotDraw {
            reason: reason.into(),
            test,
        }
    }

    /// Recover from a terminal result without printing again (H2: cannot-draw
    /// must not trap the user). Any terminal result can be dismissed.
    pub(crate) fn dismiss(&self) -> Self {
        Self::Idle
    }

    pub(crate) fn is_busy(&self) -> bool {
        matches!(self, Self::Sending { .. })
    }

    pub(crate) fn is_terminal(&self) -> bool {
        matches!(
            self,
            Self::Sent { .. }
                | Self::Reported { .. }
                | Self::Failed { .. }
                | Self::CannotDraw { .. }
        )
    }

    /// Whether the Print screen wipes this result while the person is on another screen.
    /// `left_while_sending`: they left while a send was still going out.
    pub(crate) fn wiped_while_away(&self, left_while_sending: bool) -> bool {
        self.is_terminal() && !matches!(self, Self::Failed { .. }) && !left_while_sending
    }

    pub(crate) fn test(&self) -> bool {
        match self {
            Self::Sending { test, .. }
            | Self::Sent { test, .. }
            | Self::Reported { test, .. }
            | Self::Failed { test, .. }
            | Self::CannotDraw { test, .. } => *test,
            Self::Idle => false,
        }
    }

    /// The heading announced and shown for the status. It names the real origin.
    pub(crate) fn headline(&self) -> String {
        match self {
            Self::Idle => String::new(),
            Self::Sending { test, origin } => format!(
                "Sending {}to the {}…",
                if *test { "the test label " } else { "" },
                origin.noun()
            ),
            Self::Sent { test, origin, .. } => format!(
                "{} sent to the {}",
                if *test { "Test label" } else { "Label" },
                origin.noun()
            ),
            Self::Reported { origin, .. } => origin.reported_heading().to_string(),
            Self::Failed { .. } => "The job did not finish".to_string(),
            Self::CannotDraw { test: false, .. } => "Can't draw this label".to_string(),
            Self::CannotDraw { test: true, .. } => "Can't draw the test label".to_string(),
        }
    }

    /// The explanation under the heading.
    pub(crate) fn detail(&self) -> Option<&str> {
        match self {
            Self::Sent { detail, .. } | Self::Reported { detail, .. } => Some(detail),
            Self::Failed { reason, .. } => Some(reason),
            Self::CannotDraw { reason, .. } => Some(reason),
            Self::Idle | Self::Sending { .. } => None,
        }
    }

    /// The concrete next step shown in the block, for the real origin.
    pub(crate) fn next(&self) -> Option<String> {
        match self {
            Self::Failed { next, .. } => Some(next.clone()),
            Self::CannotDraw { test: true, .. } => Some(
                "The built-in test label could not be drawn; change the printer's size or resolution, or try the Simulator."
                    .to_string(),
            ),
            Self::CannotDraw { test: false, .. } => {
                Some("Fix the label in Design, then print again.".to_string())
            }
            Self::Sent { origin, .. } => Some(origin.sent_next().to_string()),
            Self::Reported { origin, .. } => Some(format!(
                "Print another or choose Done; the {} reported the result above.",
                origin.noun()
            )),
            Self::Idle | Self::Sending { .. } => None,
        }
    }

    pub(crate) fn at(&self) -> Option<&str> {
        match self {
            Self::Sent { at, .. } | Self::Reported { at, .. } => Some(at),
            _ => None,
        }
    }

    /// The CSS modifier and ARIA role for the block.
    pub(crate) fn class(&self) -> &'static str {
        match self {
            Self::Idle => "result-block idle",
            Self::Sending { .. } => "result-block sending",
            Self::Sent { .. } => "result-block sent",
            Self::Reported { .. } => "result-block reported",
            Self::Failed { .. } => "result-block failed",
            Self::CannotDraw { .. } => "result-block cannot-draw",
        }
    }

    pub(crate) fn role(&self) -> &'static str {
        match self {
            Self::Failed { .. } | Self::CannotDraw { .. } => "alert",
            _ => "status",
        }
    }
}

/// The wall clock time, `HH:MM`.
fn clock_text(hours: u8, minutes: u8) -> String {
    format!("{hours:02}:{minutes:02}")
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn clock_now() -> String {
    // The browser's own local time.
    let now = js_sys::Date::new_0();
    clock_text(now.get_hours() as u8, now.get_minutes() as u8)
}

/// The time of `now` in `timezone`. A UTC zone is named, so a computer whose own zone could
/// not be read does not pass UTC off as its local time. Kept pure for tests.
#[cfg(not(target_arch = "wasm32"))]
fn clock_in(now: time::OffsetDateTime, timezone: &time_tz::Tz) -> String {
    use time_tz::{OffsetDateTimeExt as _, TimeZone as _};
    let local = now.to_timezone(timezone);
    let text = clock_text(local.hour(), local.minute());
    if matches!(timezone.name(), "UTC" | "Etc/UTC") {
        format!("{text} UTC")
    } else {
        text
    }
}

/// The time of `now` at a fixed offset from UTC, in minutes east. Kept pure for tests.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(kind_mobile), allow(dead_code))]
fn clock_at_offset(now: time::OffsetDateTime, minutes_east: i32) -> Option<String> {
    let offset = time::UtcOffset::from_whole_seconds(minutes_east.checked_mul(60)?).ok()?;
    let local = now.to_offset(offset);
    Some(clock_text(local.hour(), local.minute()))
}

/// The phone's offset from UTC in minutes east, as its web view reports it; `NOT_LEARNED` until
/// [`watch_local_offset`] has reported. Native code on a phone cannot read the zone itself (Android has
/// no `/etc/localtime`), so the time of a result read "UTC" there.
#[cfg(kind_mobile)]
static PAGE_OFFSET_MINUTES: std::sync::atomic::AtomicI32 =
    std::sync::atomic::AtomicI32::new(NOT_LEARNED);
#[cfg(kind_mobile)]
const NOT_LEARNED: i32 = i32::MIN;

/// The page's script for [`watch_local_offset`]: a fixed text. It reports the offset at once and
/// again each time the app is shown after being away, since the phone may have crossed a
/// daylight-saving change or a time zone meanwhile (the process stays alive in the background).
#[cfg(kind_mobile)]
const OFFSET_WATCH_JS: &str = "const send = () => dioxus.send(-new Date().getTimezoneOffset());
send();
document.addEventListener('visibilitychange', () => { if (!document.hidden) send(); });";

/// Keeps [`PAGE_OFFSET_MINUTES`] current for the whole run of the app.
#[cfg(kind_mobile)]
pub(crate) async fn watch_local_offset() {
    let mut page = document::eval(OFFSET_WATCH_JS);
    while let Ok(minutes) = page.recv::<i32>().await {
        PAGE_OFFSET_MINUTES.store(minutes, std::sync::atomic::Ordering::Relaxed);
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn clock_now() -> String {
    let now = time::OffsetDateTime::now_utc();
    #[cfg(kind_mobile)]
    {
        let learned = PAGE_OFFSET_MINUTES.load(std::sync::atomic::Ordering::Relaxed);
        if learned != NOT_LEARNED
            && let Some(text) = clock_at_offset(now, learned)
        {
            return text;
        }
    }
    clock_in(now, reyin_templates::local_timezone())
}

/// Move focus to the result heading after a result arrives (F-04 keyboard), and scroll the
/// result into view: a focused heading behind the pinned Print bar is not scrolled by the browser.
pub(crate) fn focus_result_heading() {
    let _ = document::eval(include_str!("result_focus.js"));
}

/// Move the display focus to the primary Print action, for "Print another".
/// The action row is mounted by the same state change, so defer one tick.
pub(crate) fn focus_primary_print() {
    let _ = document::eval(
        "setTimeout(() => document.getElementById('print-primary-action')?.focus(), 0)",
    );
}

/// Move focus to the current mode button after Done/Edit changes the screen.
pub(crate) fn focus_mode_button() {
    let _ = document::eval(
        "setTimeout(() => (document.querySelector('.welcome .welcome-card:not(:disabled), .screen:not([hidden]):not([inert]) .canvas-root') || document.querySelector('.app'))?.focus(), 0)",
    );
}

/// The persistent result block. It is not a toast: the block stays until the
/// user prints another label, dismisses it or leaves.
#[component]
pub(crate) fn ResultBlock(
    status: PrintStatus,
    #[props(default)] on_print_another: Option<EventHandler<()>>,
    #[props(default)] on_done: Option<EventHandler<()>>,
    #[props(default)] on_retry: Option<EventHandler<()>>,
    #[props(default)] on_back: Option<EventHandler<()>>,
    #[props(default)] on_dismiss: Option<EventHandler<()>>,
    #[props(default)] on_edit_design: Option<EventHandler<()>>,
    /// The id of the heading; a second block on the page (the queue drawer's)
    /// passes its own so ids stay unique.
    #[props(default = "print-result-title")]
    title_id: &'static str,
) -> Element {
    if status == PrintStatus::Idle {
        return rsx! {};
    }
    let role = status.role();
    let class = status.class();
    let busy = status.is_busy();
    let test = status.test();
    let headline = status.headline();
    let detail = status.detail().map(str::to_string);
    let next = status.next();
    let at = status.at().map(str::to_string);
    let terminal = status.is_terminal();
    let failed = matches!(status, PrintStatus::Failed { .. });
    let cannot_draw = matches!(status, PrintStatus::CannotDraw { .. });
    let recovery = crate::print::recovery::for_status(&status);
    // Sent and failed results never imply a label was printed.
    let honest = matches!(status, PrintStatus::Sent { .. });
    rsx! {
        section {
            class: "{class}",
            role: "{role}",
            "aria-labelledby": "{title_id}",
            "aria-busy": if busy { "true" } else { "false" },
            h2 {
                id: "{title_id}",
                class: "result-head",
                tabindex: "-1",
                if busy {
                    Info {}
                } else if failed || cannot_draw {
                    Alert {}
                } else {
                    Check {}
                }
                span { "{headline}" }
            }
            if let Some(detail) = detail {
                p { class: "result-detail", "{detail}" }
            }
            if test {
                p { class: "hint", "This was the built-in test label; your label is unchanged." }
            }
            if let Some(at) = at {
                p { class: "hint", "at {at}" }
            }
            if let Some(next) = next {
                p { class: "result-next", "{next}" }
            }
            if let Some(rec) = recovery {
                div { class: "recovery",
                    h3 { class: "recovery-head", "What to do" }
                    p { class: "recovery-label", "Check" }
                    ol { class: "recovery-list",
                        for item in rec.check { li { "{item}" } }
                    }
                    p { class: "recovery-label", "Try" }
                    ol { class: "recovery-list",
                        for item in rec.try_next { li { "{item}" } }
                    }
                    p { class: "recovery-label", "Sending again" }
                    p { class: "recovery-send", "{rec.send}" }
                }
            }
            if honest {
                p { class: "callout", "{crate::print::recovery::SENT_IS_NOT_PRINTED}" }
            }
            if terminal {
                div { class: "result-actions",
                    if failed || cannot_draw {
                        if let Some(retry) = on_retry {
                            button { r#type: "button", onclick: move |_| retry.call(()), "Try again" }
                        }
                    }
                    if cannot_draw {
                        if let Some(edit) = on_edit_design {
                            button { r#type: "button", onclick: move |_| edit.call(()), "Edit in Design" }
                        }
                    }
                    if !failed && !cannot_draw {
                        if let Some(another) = on_print_another {
                            button { r#type: "button", onclick: move |_| another.call(()), "Print another" }
                        }
                    }
                    if let Some(back) = on_back {
                        button { r#type: "button", onclick: move |_| back.call(()), "Back" }
                    }
                    if cannot_draw {
                        if let Some(dismiss) = on_dismiss {
                            button { r#type: "button", onclick: move |_| dismiss.call(()), "Dismiss" }
                        }
                    }
                    if let Some(done) = on_done {
                        button { r#type: "button", onclick: move |_| done.call(()), "Done" }
                    }
                }
            }
        }
    }
}

/// Map the desktop printer outcome to a truthful status. A confirmed label
/// count is a printer result; zero labels is "sent", not printed. `calibrate`: the printer
/// offers "Calibrate for this roll", which the stop advice names.
#[cfg(feature = "desktop")]
pub(crate) fn from_outcome(outcome: &crate::real_print::Outcome, calibrate: bool) -> SendResult {
    use crate::real_print::Outcome;
    let outcome = match outcome {
        Outcome::Printed { labels } => {
            if *labels > 0 {
                SendOutcome::Reported {
                    detail: format!("The printer reported: {labels} label(s) confirmed."),
                }
            } else {
                SendOutcome::Sent {
                    detail:
                        "Sent to the printer. It did not report a printed label; check the printer."
                            .to_string(),
                }
            }
        }
        Outcome::NeedsAttention(why) => SendOutcome::Failed {
            reason: format!("The printer stopped ({why}). The job was cancelled."),
            next: "Check the paper, the cover and the connection, then print again.".to_string(),
        },
        Outcome::GapNotFound => SendOutcome::Failed {
            reason: format!(
                "{} The job was cancelled.",
                crate::real_print::GAP_NOT_FOUND
            ),
            next: crate::real_print::gap_not_found_next(calibrate),
        },
        Outcome::NoAnswer {
            bluetooth,
            partly_sent,
        } => SendOutcome::Failed {
            reason: crate::real_print::no_answer(*bluetooth).to_string(),
            next: crate::real_print::no_answer_next(*partly_sent),
        },
        Outcome::Failed(why) => SendOutcome::Failed {
            reason: format!("The print failed: {why}."),
            next: "Check the connection and the printer, then try again.".to_string(),
        },
    };
    SendResult {
        origin: SendOrigin::Printer,
        outcome,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sent(origin: SendOrigin) -> PrintStatus {
        PrintStatus::from_send(
            SendResult {
                origin,
                outcome: SendOutcome::Sent {
                    detail: "Sent to the target.".into(),
                },
            },
            false,
        )
    }

    /// Leaving Print while a label is going out does not lose how it ended: the send goes on
    /// (the screen is only hidden) and its result is waiting when the person comes back. A
    /// result they had already seen when they left is old by then and is wiped, as before.
    #[test]
    fn the_result_of_a_send_that_was_going_out_when_the_person_left_is_kept() {
        let reported = PrintStatus::from_send(
            SendResult {
                origin: SendOrigin::Printer,
                outcome: SendOutcome::Reported {
                    detail: "Done.".into(),
                },
            },
            false,
        );
        let failed = PrintStatus::failed("cover open", false, SendOrigin::Printer);
        let cannot_draw = PrintStatus::cannot_draw("no", false);
        for kept in [sent(SendOrigin::Printer), reported.clone()] {
            assert!(
                kept.wiped_while_away(false),
                "seen before leaving: {kept:?}"
            );
            assert!(!kept.wiped_while_away(true), "left while sending: {kept:?}");
        }
        // A failure stays either way; so does a result with nothing to wipe.
        assert!(!failed.wiped_while_away(false) && !failed.wiped_while_away(true));
        assert!(cannot_draw.wiped_while_away(false));
        assert!(!cannot_draw.wiped_while_away(true));
        let sending = PrintStatus::Sending {
            test: false,
            origin: SendOrigin::Printer,
        };
        assert!(!sending.wiped_while_away(false) && !sending.wiped_while_away(true));
        assert!(!PrintStatus::idle().wiped_while_away(false));
    }

    #[test]
    fn a_simulator_sent_result_does_not_say_printer() {
        let status = sent(SendOrigin::Simulator);
        assert!(matches!(status, PrintStatus::Sent { .. }));
        assert!(status.headline().contains("simulator"));
        assert!(!status.headline().contains("printer"));
        assert!(status.next().unwrap_or_default().contains("no paper"));
        assert!(status.is_terminal());
        assert!(!status.is_busy());
    }

    #[test]
    fn the_count_of_several_copies_says_it_is_for_the_last_one() {
        let reported = PrintStatus::from_send(
            SendResult {
                origin: SendOrigin::Printer,
                outcome: SendOutcome::Reported {
                    detail: "The printer reported: 1 label(s) confirmed.".into(),
                },
            },
            false,
        );
        let several = reported.clone().of_last_copy(5);
        assert_eq!(
            several.detail(),
            Some("For the last of 5 copies: The printer reported: 1 label(s) confirmed.")
        );
        // One copy, a failure or an idle screen are left as they are.
        assert_eq!(reported.clone().of_last_copy(1), reported);
        let failed = PrintStatus::failed("The printer stopped.", false, SendOrigin::Printer);
        assert_eq!(failed.clone().of_last_copy(5), failed);
    }

    #[test]
    fn a_server_result_names_the_print_server() {
        let status = PrintStatus::from_send(
            SendResult {
                origin: SendOrigin::Server,
                outcome: SendOutcome::Reported {
                    detail: "The print server reported: Completed.".into(),
                },
            },
            false,
        );
        assert!(status.headline().contains("print server"));
        assert!(!status.headline().contains("printer"));
        assert!(status.detail().unwrap_or_default().contains("reported"));
        assert!(status.at().is_some());
    }

    #[test]
    fn a_printer_reported_result_keeps_the_printer_words() {
        let status = PrintStatus::from_send(
            SendResult {
                origin: SendOrigin::Printer,
                outcome: SendOutcome::Reported {
                    detail: "The printer reported: 2 label(s) confirmed.".into(),
                },
            },
            false,
        );
        assert!(status.headline().contains("printer"));
        assert!(status.detail().unwrap_or_default().contains("reported"));
    }

    #[test]
    fn a_failure_keeps_a_next_step_and_origin() {
        let status = PrintStatus::failed("The printer stopped.", true, SendOrigin::Printer);
        assert!(matches!(status, PrintStatus::Failed { .. }));
        assert!(status.test());
        assert!(
            status
                .next()
                .unwrap_or_default()
                .contains("Check the printer")
        );
        assert!(status.is_terminal());
        assert_eq!(status.role(), "alert");
        let simulator = PrintStatus::failed("no answer", false, SendOrigin::Simulator);
        assert!(
            simulator.next().unwrap_or_default().contains("simulator"),
            "a simulator failure must not send the user to a printer"
        );
        let server = PrintStatus::failed("timeout", false, SendOrigin::Server);
        assert!(server.next().unwrap_or_default().contains("print server"));
    }

    #[test]
    fn the_failure_headline_is_origin_neutral() {
        for origin in [
            SendOrigin::Printer,
            SendOrigin::Simulator,
            SendOrigin::Server,
        ] {
            let status = PrintStatus::failed("no answer", false, origin);
            assert_eq!(status.headline(), "The job did not finish");
            let headline = status.headline().to_lowercase();
            assert!(!headline.contains("printer"));
            assert!(!headline.contains("simulator"));
            assert!(!headline.contains("server"));
        }
    }

    #[test]
    fn cannot_draw_is_an_alert_with_a_next_step() {
        let status = PrintStatus::cannot_draw("barcode is too wide", false);
        assert!(matches!(status, PrintStatus::CannotDraw { .. }));
        assert_eq!(status.role(), "alert");
        assert!(status.next().unwrap_or_default().contains("Design"));
        assert!(!status.test());
    }

    #[test]
    fn a_test_label_that_cannot_draw_names_the_test_label() {
        let status = PrintStatus::cannot_draw("no room", true);
        assert!(status.headline().contains("test label"));
        assert!(status.next().unwrap_or_default().contains("Simulator"));
    }

    #[test]
    fn sending_is_busy_and_not_terminal() {
        let status = PrintStatus::Sending {
            test: false,
            origin: SendOrigin::Printer,
        };
        assert!(status.is_busy());
        assert!(!status.is_terminal());
        assert_eq!(status.role(), "status");
        assert_eq!(status.headline(), "Sending to the printer…");
        assert_eq!(
            PrintStatus::Sending {
                test: false,
                origin: SendOrigin::Server,
            }
            .headline(),
            "Sending to the print server…"
        );
    }

    #[test]
    fn cannot_draw_dismisses_and_the_flow_can_print_again() {
        let mut status = PrintStatus::cannot_draw("bad label", false);
        assert!(status.is_terminal());
        status = status.dismiss();
        assert_eq!(status, PrintStatus::Idle);
        assert!(!status.is_terminal());
        status = PrintStatus::Sending {
            test: false,
            origin: SendOrigin::Printer,
        };
        assert!(status.is_busy());
        status = PrintStatus::from_send(
            SendResult {
                origin: SendOrigin::Printer,
                outcome: SendOutcome::Sent {
                    detail: "Sent to the printer.".into(),
                },
            },
            false,
        );
        assert!(matches!(status, PrintStatus::Sent { .. }));
        assert!(!status.is_busy());
        assert!(status.is_terminal());
    }

    #[test]
    fn the_job_time_is_the_local_time() {
        let noon = time::OffsetDateTime::UNIX_EPOCH + time::Duration::hours(12);
        let zone = |name| time_tz::timezones::get_by_name(name).expect("zone");
        assert_eq!(clock_in(noon, zone("America/Sao_Paulo")), "09:00");
        assert_eq!(clock_in(noon, zone("UTC")), "12:00 UTC");
    }

    /// A phone cannot name its zone to native code, so its page's offset gives the local time:
    /// "22:20 UTC" was shown while the phone's clock read 19:20.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_page_offset_gives_the_local_time_without_a_utc_label() {
        let evening = time::OffsetDateTime::UNIX_EPOCH + time::Duration::minutes(22 * 60 + 20);
        assert_eq!(clock_at_offset(evening, -180).as_deref(), Some("19:20"));
        assert_eq!(clock_at_offset(evening, 330).as_deref(), Some("03:50"));
        assert_eq!(clock_at_offset(evening, 0).as_deref(), Some("22:20"));
        assert_eq!(clock_at_offset(evening, i32::MAX), None);
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn desktop_outcomes_map_to_sent_reported_or_failed() {
        use crate::real_print::Outcome;
        let reported = from_outcome(&Outcome::Printed { labels: 1 }, false);
        assert!(matches!(reported.outcome, SendOutcome::Reported { .. }));
        assert_eq!(reported.origin, SendOrigin::Printer);
        let sent = from_outcome(&Outcome::Printed { labels: 0 }, false);
        assert!(matches!(sent.outcome, SendOutcome::Sent { .. }));
        let failed = from_outcome(&Outcome::Failed("no answer".into()), false);
        assert!(matches!(failed.outcome, SendOutcome::Failed { .. }));
        let attention = from_outcome(&Outcome::NeedsAttention("cover".into()), false);
        assert!(matches!(attention.outcome, SendOutcome::Failed { .. }));
        let SendOutcome::Failed { reason, next } =
            from_outcome(&Outcome::GapNotFound, false).outcome
        else {
            panic!("a missing gap is a failed print");
        };
        assert!(reason.starts_with("The printer stopped early."));
        assert!(next.starts_with("Many printers keep the gap setting from the last roll"));
        assert!(!next.contains("Printer settings"));
        // A printer that calibrates on command: the advice names the button.
        let SendOutcome::Failed { next, .. } = from_outcome(&Outcome::GapNotFound, true).outcome
        else {
            panic!("a missing gap is a failed print");
        };
        assert!(
            next.contains("or use Calibrate for this roll in Printer settings, then print again."),
            "{next}"
        );
    }
}
